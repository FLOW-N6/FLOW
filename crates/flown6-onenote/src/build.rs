//! Writes small synthetic OneNote files (tests, catalog fixtures): a section with pages, text,
//! an author, an attachment and an earlier revision, or a table of contents. The layout follows
//! what OneNote writes (object groups with their own ID tables, object spaces per page, a
//! transaction log), so the reader is exercised on the same paths as with real files.

use crate::bytes::Guid;
use crate::store::{
    GUID_FILE_DATA_FOOTER, GUID_FILE_DATA_HEADER, GUID_FORMAT, GUID_ONE, GUID_ONETOC2,
};

/// A page of a synthetic section.
#[derive(Debug, Clone, Default)]
pub struct PageSpec {
    pub title: String,
    pub paragraphs: Vec<String>,
    /// Unix seconds; creation of the page and change time of its paragraphs.
    pub time: i64,
    /// (file name, content, extension)
    pub attachment: Option<(String, Vec<u8>, String)>,
    /// Text of an earlier revision that the current one replaced.
    pub earlier: Option<String>,
    /// Leave out the page's own creation and change time (only its paragraphs have times).
    pub no_page_times: bool,
}

const AUTHOR: &str = "Quorvin Testperson";

fn guid(k: u32) -> Guid {
    let mut b = [0x5Au8; 16];
    b[..4].copy_from_slice(&k.to_le_bytes());
    b[8] = 0x8F;
    Guid(b)
}

fn time32(unix: i64) -> u32 {
    (unix - 315_532_800).clamp(0, i64::from(u32::MAX)) as u32
}

fn filetime(unix: i64) -> u64 {
    ((unix + 11_644_473_600).max(0) as u64) * 10_000_000
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Property values of the writer.
enum P {
    Text(String),
    Ansi(String),
    Bytes(Vec<u8>),
    U32(u32),
    U64(u64),
    Oids(Vec<u32>),
    Osids(Vec<u32>),
}

/// ObjectSpaceObjectPropSet with `(property id with type bits, value)`.
fn propset(props: &[(u32, P)]) -> Vec<u8> {
    let mut oids: Vec<u32> = Vec::new();
    let mut osids: Vec<u32> = Vec::new();
    let mut data = Vec::new();
    for (prid, v) in props {
        let single = (prid >> 26) & 0x1F == 0x8 || (prid >> 26) & 0x1F == 0xA;
        match v {
            P::Text(t) => {
                let b = utf16z(t);
                data.extend((b.len() as u32).to_le_bytes());
                data.extend(b);
            }
            P::Ansi(t) => {
                let b: Vec<u8> = t
                    .chars()
                    .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
                    .collect();
                data.extend((b.len() as u32).to_le_bytes());
                data.extend(b);
            }
            P::Bytes(b) => {
                data.extend((b.len() as u32).to_le_bytes());
                data.extend(b);
            }
            P::U32(x) => data.extend(x.to_le_bytes()),
            P::U64(x) => data.extend(x.to_le_bytes()),
            P::Oids(v) => {
                if !single {
                    data.extend((v.len() as u32).to_le_bytes());
                }
                oids.extend(v);
            }
            P::Osids(v) => {
                if !single {
                    data.extend((v.len() as u32).to_le_bytes());
                }
                osids.extend(v);
            }
        }
    }
    let mut out = Vec::new();
    let osid_absent = if osids.is_empty() { 1u32 << 31 } else { 0 };
    out.extend((oids.len() as u32 | osid_absent).to_le_bytes());
    for o in &oids {
        out.extend(o.to_le_bytes());
    }
    if !osids.is_empty() {
        out.extend((osids.len() as u32).to_le_bytes());
        for o in &osids {
            out.extend(o.to_le_bytes());
        }
    }
    out.extend((props.len() as u16).to_le_bytes());
    for (prid, _) in props {
        out.extend(prid.to_le_bytes());
    }
    out.extend(data);
    out
}

/// CompactID: `n` with table index `index`.
fn cid(n: u8, index: u32) -> u32 {
    u32::from(n) | (index << 8)
}

fn exguid(g: Guid, n: u32) -> Vec<u8> {
    let mut v = g.0.to_vec();
    v.extend(n.to_le_bytes());
    v
}

/// A revision to write: id, the revision it depends on, its object group, roots `(role, n)`.
type Rev = (Guid, Option<Guid>, (u64, u64), Vec<(u32, u32)>);

struct W {
    buf: Vec<u8>,
    next_list: u32,
    /// (list id, node count)
    lists: Vec<(u32, u32)>,
}

impl W {
    fn put(&mut self, b: &[u8]) -> (u64, u64) {
        while !self.buf.len().is_multiple_of(8) {
            self.buf.push(0);
        }
        let off = self.buf.len() as u64;
        self.buf.extend_from_slice(b);
        (off, b.len() as u64)
    }

    fn node(id: u16, fcr: Option<((u64, u64), u8)>, body: &[u8]) -> Vec<u8> {
        let refl = if fcr.is_some() { 12 } else { 0 };
        let size = 4 + refl + body.len();
        let base = fcr.map_or(0u32, |(_, b)| u32::from(b));
        let h = u32::from(id) | ((size as u32) << 10) | (base << 27);
        let mut v = h.to_le_bytes().to_vec();
        if let Some(((stp, cb), _)) = fcr {
            v.extend(stp.to_le_bytes());
            v.extend((cb as u32).to_le_bytes());
        }
        v.extend_from_slice(body);
        v
    }

    fn list(&mut self, nodes: &[Vec<u8>]) -> (u64, u64) {
        let id = self.next_list;
        self.next_list += 1;
        self.lists.push((id, nodes.len() as u32));
        let mut f = Vec::new();
        f.extend(0xA456_7AB1_F5F7_F4C4u64.to_le_bytes());
        f.extend(id.to_le_bytes());
        f.extend(0u32.to_le_bytes());
        for n in nodes {
            f.extend(n);
        }
        f.extend(u64::MAX.to_le_bytes());
        f.extend(0u32.to_le_bytes());
        f.extend(0x8BC2_15C3_8233_BA4Bu64.to_le_bytes());
        self.put(&f)
    }

    /// Object group list with its ID table (`(index, guid)`) and declarations
    /// `(compact oid, jcid, property set)`.
    fn group(
        &mut self,
        table: &[(u32, Guid)],
        objs: &[(u32, u32, Vec<u8>)],
        extra: Vec<Vec<u8>>,
    ) -> (u64, u64) {
        let mut nodes = vec![W::node(0x0B4, None, &exguid(guid(0xF00), 1))];
        nodes.push(W::node(0x022, None, &[]));
        for (i, g) in table {
            let mut b = i.to_le_bytes().to_vec();
            b.extend(g.0);
            nodes.push(W::node(0x024, None, &b));
        }
        nodes.push(W::node(0x028, None, &[]));
        for (oid, jcid, ps) in objs {
            let fcr = self.put(ps);
            let mut b = oid.to_le_bytes().to_vec();
            b.extend(jcid.to_le_bytes());
            b.push(0);
            b.push(1);
            nodes.push(W::node(0x0A4, Some((fcr, 1)), &b));
        }
        nodes.extend(extra);
        nodes.push(W::node(0x0B8, None, &[]));
        self.list(&nodes)
    }

    /// Revision manifest list of one object space with the given revisions:
    /// `(rid, dependent, object group, roots)`.
    fn revisions(&mut self, gosid: Guid, revs: &[Rev]) -> (u64, u64) {
        let mut b = exguid(gosid, 1);
        b.extend(0u32.to_le_bytes());
        let mut nodes = vec![W::node(0x014, None, &b)];
        for (rid, dep, group, roots) in revs {
            let mut s = exguid(*rid, 1);
            s.extend(dep.map_or(vec![0; 20], |d| exguid(d, 1)));
            s.extend(1u32.to_le_bytes());
            s.extend(0u16.to_le_bytes());
            nodes.push(W::node(0x01E, None, &s));
            nodes.push(W::node(0x0B0, Some((*group, 2)), &exguid(guid(0xF00), 1)));
            for (role, n) in roots {
                let mut r = exguid(gosid, *n);
                r.extend(role.to_le_bytes());
                nodes.push(W::node(0x05A, None, &r));
            }
            nodes.push(W::node(0x01C, None, &[]));
        }
        self.list(&nodes)
    }

    fn space(&mut self, gosid: Guid, revisions: (u64, u64)) -> (u64, u64) {
        let start = W::node(0x00C, None, &exguid(gosid, 1));
        let r = W::node(0x010, Some((revisions, 2)), &[]);
        self.list(&[start, r])
    }

    fn finish(mut self, kind: Guid, file: Guid, ffv: u32, root: (u64, u64)) -> Vec<u8> {
        // Transaction log: one transaction with the counts of all lists.
        let mut t = Vec::new();
        for (id, count) in &self.lists {
            t.extend(id.to_le_bytes());
            t.extend(count.to_le_bytes());
        }
        t.extend(1u32.to_le_bytes());
        t.extend(0u32.to_le_bytes());
        t.extend(u64::MAX.to_le_bytes());
        t.extend(0u32.to_le_bytes());
        let tlog = self.put(&t);
        while !self.buf.len().is_multiple_of(8) {
            self.buf.push(0);
        }
        let len = self.buf.len() as u64;
        let h = &mut self.buf[..1024];
        h[..16].copy_from_slice(&kind.0);
        h[16..32].copy_from_slice(&file.0);
        h[48..64].copy_from_slice(&GUID_FORMAT.0);
        for k in 0..4 {
            h[64 + 4 * k..68 + 4 * k].copy_from_slice(&ffv.to_le_bytes());
        }
        h[88..92].copy_from_slice(&u32::MAX.to_le_bytes());
        h[96..100].copy_from_slice(&1u32.to_le_bytes());
        h[112..116].copy_from_slice(&u32::MAX.to_le_bytes());
        let fcr = |h: &mut [u8], at: usize, (stp, cb): (u64, u64)| {
            h[at..at + 8].copy_from_slice(&stp.to_le_bytes());
            h[at + 8..at + 12].copy_from_slice(&(cb as u32).to_le_bytes());
        };
        fcr(h, 148, (u64::MAX, 0));
        fcr(h, 160, tlog);
        fcr(h, 172, root);
        fcr(h, 184, (u64::MAX, 0));
        h[196..204].copy_from_slice(&len.to_le_bytes());
        h[212..228].copy_from_slice(&guid(0xFEED).0);
        h[228..236].copy_from_slice(&1u64.to_le_bytes());
        self.buf
    }
}

fn writer() -> W {
    W {
        buf: vec![0; 1024],
        next_list: 0x10,
        lists: Vec::new(),
    }
}

/// Property IDs with type bits, as written.
mod prid {
    pub const ELEMENT_CHILD_NODES: u32 = 0x2400_1C20;
    pub const CONTENT_CHILD_NODES: u32 = 0x2400_1C1F;
    pub const CHILD_GRAPH_SPACE_ELEMENT_NODES: u32 = 0x2C00_1D63;
    pub const RICH_EDIT_TEXT_UNICODE: u32 = 0x1C00_1C22;
    pub const TEXT_EXTENDED_ASCII: u32 = 0x1C00_3498;
    pub const LAST_MODIFIED_TIME: u32 = 0x1400_1D7A;
    pub const AUTHOR_MOST_RECENT: u32 = 0x2000_1D79;
    pub const AUTHOR: u32 = 0x1C00_1D75;
    pub const CACHED_TITLE_STRING: u32 = 0x1C00_1CF3;
    pub const TOPOLOGY_CREATION_TIMESTAMP: u32 = 0x1800_1C65;
    pub const LAST_MODIFIED_TIMESTAMP: u32 = 0x1800_1D77;
    pub const PAGE_LEVEL: u32 = 0x1400_1DFF;
    pub const EMBEDDED_FILE_NAME: u32 = 0x1C00_1D9C;
    pub const EMBEDDED_FILE_CONTAINER: u32 = 0x2000_1D9B;
    pub const WZ_HYPERLINK_URL: u32 = 0x1C00_1E20;
    pub const FOLDER_CHILD_FILENAME: u32 = 0x1C00_1D6B;
    pub const FILE_IDENTITY_GUID: u32 = 0x1C00_1D94;
    pub const ORDERING_ID: u32 = 0x1400_1CB9;
    pub const TOC_CHILDREN: u32 = 0x2400_1CF6;
}

/// A section (`.one`) with the given pages.
pub fn section(pages: &[PageSpec]) -> Vec<u8> {
    let mut w = writer();
    let mut file_store = Vec::new();
    let mut page_spaces = Vec::new();
    for (k, p) in pages.iter().enumerate() {
        let sp = guid(0x100 + k as u32);
        let t = |n| cid(n, 0);
        let mut objs: Vec<(u32, u32, Vec<u8>)> = vec![(
            t(10),
            0x0006_0037,
            propset(&[(prid::CONTENT_CHILD_NODES, P::Oids(vec![t(12)]))]),
        )];
        objs.push((t(11), 0x0002_0030, {
            let mut props = vec![
                (prid::CACHED_TITLE_STRING, P::Text(p.title.clone())),
                (prid::PAGE_LEVEL, P::U32(1)),
            ];
            if !p.no_page_times {
                let t = P::U64(filetime(p.time));
                props.push((prid::TOPOLOGY_CREATION_TIMESTAMP, t));
            }
            propset(&props)
        }));
        objs.push((
            t(13),
            0x0012_0001,
            propset(&[(prid::AUTHOR, P::Text(AUTHOR.into()))]),
        ));
        objs.push((
            t(19),
            0x0002_0044,
            if p.no_page_times {
                propset(&[])
            } else {
                propset(&[(prid::LAST_MODIFIED_TIMESTAMP, P::U64(filetime(p.time + 60)))])
            },
        ));
        // Title area.
        objs.push((
            t(14),
            0x0006_002C,
            propset(&[(prid::ELEMENT_CHILD_NODES, P::Oids(vec![t(16)]))]),
        ));
        objs.push((
            t(16),
            0x0006_000D,
            propset(&[(prid::CONTENT_CHILD_NODES, P::Oids(vec![t(17)]))]),
        ));
        objs.push((
            t(17),
            0x0006_000E,
            propset(&[(prid::RICH_EDIT_TEXT_UNICODE, P::Text(p.title.clone()))]),
        ));
        // Body: one outline element per paragraph, alternately single-byte and Unicode text.
        let mut elems = Vec::new();
        for (i, text) in p.paragraphs.iter().enumerate() {
            let (oe, rt) = (t(20 + 2 * i as u8), t(21 + 2 * i as u8));
            elems.push(oe);
            objs.push((
                oe,
                0x0006_000D,
                propset(&[
                    (prid::LAST_MODIFIED_TIME, P::U32(time32(p.time + 30))),
                    (prid::AUTHOR_MOST_RECENT, P::Oids(vec![t(13)])),
                    (prid::CONTENT_CHILD_NODES, P::Oids(vec![rt])),
                ]),
            ));
            let latin1 = text.chars().all(|c| u32::from(c) < 256);
            let text_prop = if i % 2 == 0 && latin1 {
                (prid::TEXT_EXTENDED_ASCII, P::Ansi(text.clone()))
            } else {
                (prid::RICH_EDIT_TEXT_UNICODE, P::Text(text.clone()))
            };
            let mut props = vec![
                (prid::LAST_MODIFIED_TIME, P::U32(time32(p.time + 30))),
                text_prop,
            ];
            if let Some(url) = text.split_whitespace().find(|w| w.starts_with("https://")) {
                props.push((prid::WZ_HYPERLINK_URL, P::Text(url.to_string())));
            }
            objs.push((rt, 0x0006_000E, propset(&props)));
        }
        let mut extra = Vec::new();
        if let Some((name, data, ext)) = &p.attachment {
            let fguid = guid(0x900 + k as u32);
            elems.push(t(60));
            objs.push((
                t(60),
                0x0006_000D,
                propset(&[(prid::CONTENT_CHILD_NODES, P::Oids(vec![t(61)]))]),
            ));
            objs.push((
                t(61),
                0x0006_0035,
                propset(&[
                    (prid::EMBEDDED_FILE_NAME, P::Text(name.clone())),
                    (prid::EMBEDDED_FILE_CONTAINER, P::Oids(vec![t(62)])),
                ]),
            ));
            let mut b = t(62).to_le_bytes().to_vec();
            b.extend(0x0008_0001u32.to_le_bytes());
            b.push(1);
            let r: Vec<u16> = format!("<ifndf>{fguid}").encode_utf16().collect();
            b.extend((r.len() as u32).to_le_bytes());
            b.extend(r.iter().flat_map(|u| u.to_le_bytes()));
            let e: Vec<u16> = ext.encode_utf16().collect();
            b.extend((e.len() as u32).to_le_bytes());
            b.extend(e.iter().flat_map(|u| u.to_le_bytes()));
            extra.push(W::node(0x072, None, &b));
            file_store.push((fguid, data.clone()));
        }
        objs.push((
            t(15),
            0x0006_000C,
            propset(&[(prid::ELEMENT_CHILD_NODES, P::Oids(elems))]),
        ));
        objs.push((
            t(12),
            0x0006_000B,
            propset(&[(prid::ELEMENT_CHILD_NODES, P::Oids(vec![t(14), t(15)]))]),
        ));
        let table = [(0u32, sp)];
        let mut revs = Vec::new();
        if let Some(old) = &p.earlier {
            let g = w.group(
                &table,
                &[(
                    t(21),
                    0x0006_000E,
                    propset(&[
                        (prid::LAST_MODIFIED_TIME, P::U32(time32(p.time))),
                        (prid::RICH_EDIT_TEXT_UNICODE, P::Text(old.clone())),
                    ]),
                )],
                Vec::new(),
            );
            revs.push((guid(0x700 + k as u32), None, g, vec![]));
        }
        let g = w.group(&table, &objs, extra);
        let dep = p.earlier.as_ref().map(|_| guid(0x700 + k as u32));
        revs.push((
            guid(0x800 + k as u32),
            dep,
            g,
            vec![(1, 10), (2, 11), (4, 19)],
        ));
        let rl = w.revisions(sp, &revs);
        page_spaces.push((sp, w.space(sp, rl)));
    }
    // Section object space: section node → page series → pages.
    let sec = guid(0x50);
    let mut table = vec![(0u32, sec)];
    let mut osids = Vec::new();
    for (k, (sp, _)) in page_spaces.iter().enumerate() {
        table.push((k as u32 + 1, *sp));
        osids.push(cid(1, k as u32 + 1));
    }
    let objs = vec![
        (
            cid(10, 0),
            0x0006_0007,
            propset(&[(prid::ELEMENT_CHILD_NODES, P::Oids(vec![cid(12, 0)]))]),
        ),
        (
            cid(12, 0),
            0x0006_0008,
            propset(&[(prid::CHILD_GRAPH_SPACE_ELEMENT_NODES, P::Osids(osids))]),
        ),
    ];
    let g = w.group(&table, &objs, Vec::new());
    let rl = w.revisions(sec, &[(guid(0x51), None, g, vec![(1, 10)])]);
    let sec_list = w.space(sec, rl);
    let mut root = vec![W::node(0x004, None, &exguid(sec, 1))];
    root.push(W::node(0x008, Some((sec_list, 2)), &exguid(sec, 1)));
    for (sp, fcr) in &page_spaces {
        root.push(W::node(0x008, Some((*fcr, 2)), &exguid(*sp, 1)));
    }
    if !file_store.is_empty() {
        let mut nodes = Vec::new();
        for (g, data) in &file_store {
            let mut o = GUID_FILE_DATA_HEADER.0.to_vec();
            o.extend((data.len() as u64).to_le_bytes());
            o.extend([0u8; 12]);
            o.extend(data);
            while !(o.len() - 36).is_multiple_of(8) {
                o.push(0);
            }
            o.extend(GUID_FILE_DATA_FOOTER.0);
            let fcr = w.put(&o);
            nodes.push(W::node(0x094, Some((fcr, 1)), &g.0));
        }
        let fl = w.list(&nodes);
        root.push(W::node(0x090, Some((fl, 2)), &[]));
    }
    let root = w.list(&root);
    w.finish(GUID_ONE, guid(0xA1), 0x2A, root)
}

/// A table of contents (`.onetoc2`) listing `sections` (file names) in this order.
pub fn toc(sections: &[&str]) -> Vec<u8> {
    let mut w = writer();
    let sp = guid(0x60);
    let mut objs = Vec::new();
    let mut kids = Vec::new();
    for (i, name) in sections.iter().enumerate() {
        let n = cid(11 + i as u8, 0);
        kids.push(n);
        objs.push((
            n,
            0x0002_0001,
            propset(&[
                (
                    prid::FILE_IDENTITY_GUID,
                    P::Bytes(guid(0xB00 + i as u32).0.to_vec()),
                ),
                (prid::ORDERING_ID, P::U32(i as u32 + 1)),
                (prid::FOLDER_CHILD_FILENAME, P::Text((*name).to_string())),
            ]),
        ));
    }
    objs.push((
        cid(10, 0),
        0x0002_0001,
        propset(&[(prid::TOC_CHILDREN, P::Oids(kids))]),
    ));
    let g = w.group(&[(0, sp)], &objs, Vec::new());
    let rl = w.revisions(sp, &[(guid(0x61), None, g, vec![(1, 10)])]);
    let list = w.space(sp, rl);
    let root = w.list(&[
        W::node(0x004, None, &exguid(sp, 1)),
        W::node(0x008, Some((list, 2)), &exguid(sp, 1)),
    ]);
    w.finish(GUID_ONETOC2, guid(0xA2), 0x1B, root)
}
