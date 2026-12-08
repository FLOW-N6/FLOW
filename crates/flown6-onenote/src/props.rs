//! Property sets of objects (MS-ONESTORE 2.6.6 ObjectSpaceObjectPropSet, 2.6.7 PropertySet) with
//! their object, object space and context references already resolved to ExtendedGUIDs.

use crate::bytes::{CompactId, ExGuid, Guid, Rd};
use std::collections::HashMap;

/// Global identification table of a revision or object group: index → GUID.
pub type IdTable = HashMap<u32, Guid>;

/// Resolves a CompactID; `None` for the nil ID and for indexes not in the table.
pub fn resolve(t: &IdTable, c: CompactId) -> Option<ExGuid> {
    if c.n == 0 && c.index == 0 {
        return None;
    }
    t.get(&c.index).map(|g| ExGuid {
        guid: *g,
        n: u32::from(c.n),
    })
}

/// A property value. References are resolved; `None` entries could not be.
#[derive(Debug, Clone)]
pub enum Val<'a> {
    Empty,
    Bool(bool),
    Int(u64),
    Bytes(&'a [u8]),
    Objects(Vec<Option<ExGuid>>),
    Spaces(Vec<Option<ExGuid>>),
    Contexts(Vec<Option<ExGuid>>),
    Sets(Vec<PropSet<'a>>),
    Set(PropSet<'a>),
}

/// The properties of an object in their stored order: `(property id without type bits, value)`.
#[derive(Debug, Clone, Default)]
pub struct PropSet<'a> {
    pub props: Vec<(u32, Val<'a>)>,
}

impl<'a> PropSet<'a> {
    pub fn get(&self, id: u32) -> Option<&Val<'a>> {
        self.props.iter().find(|(p, _)| *p == id).map(|(_, v)| v)
    }

    pub fn bytes(&self, id: u32) -> Option<&'a [u8]> {
        match self.get(id)? {
            Val::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn int(&self, id: u32) -> Option<u64> {
        match self.get(id)? {
            Val::Int(v) => Some(*v),
            _ => None,
        }
    }
}

/// Nesting of property sets at most.
const MAX_DEPTH: usize = 16;

struct Streams {
    oids: Vec<Option<ExGuid>>,
    osids: Vec<Option<ExGuid>>,
    ctxs: Vec<Option<ExGuid>>,
    oi: usize,
    si: usize,
    ci: usize,
}

fn take(v: &[Option<ExGuid>], i: &mut usize, n: usize) -> Option<Vec<Option<ExGuid>>> {
    let end = i.checked_add(n)?;
    let s = v.get(*i..end)?.to_vec();
    *i = end;
    Some(s)
}

/// Parses an ObjectSpaceObjectPropSet; `None` if the data does not hold one.
pub fn parse<'a>(data: &'a [u8], table: &IdTable) -> Option<PropSet<'a>> {
    let mut r = Rd::new(data);
    let ids = |r: &mut Rd<'a>, count: usize| -> Option<Vec<Option<ExGuid>>> {
        if count > r.remaining() / 4 {
            return None;
        }
        (0..count)
            .map(|_| r.compact_id().map(|c| resolve(table, c)))
            .collect()
    };
    let h = r.u32()?;
    let oids = ids(&mut r, (h & 0x00FF_FFFF) as usize)?;
    let mut osids = Vec::new();
    let mut ctxs = Vec::new();
    if h >> 31 == 0 {
        let h2 = r.u32()?;
        osids = ids(&mut r, (h2 & 0x00FF_FFFF) as usize)?;
        if (h2 >> 30) & 1 == 1 {
            let h3 = r.u32()?;
            ctxs = ids(&mut r, (h3 & 0x00FF_FFFF) as usize)?;
        }
    }
    let mut s = Streams {
        oids,
        osids,
        ctxs,
        oi: 0,
        si: 0,
        ci: 0,
    };
    set(&mut r, &mut s, 0)
}

fn set<'a>(r: &mut Rd<'a>, s: &mut Streams, depth: usize) -> Option<PropSet<'a>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let c = r.u16()? as usize;
    if c > r.remaining() / 4 {
        return None;
    }
    let prids: Vec<u32> = (0..c).map(|_| r.u32()).collect::<Option<_>>()?;
    let mut props = Vec::with_capacity(c);
    for prid in prids {
        let v = value(r, s, prid, depth)?;
        props.push((prid & 0x03FF_FFFF, v));
    }
    Some(PropSet { props })
}

fn value<'a>(r: &mut Rd<'a>, s: &mut Streams, prid: u32, depth: usize) -> Option<Val<'a>> {
    let count = |r: &mut Rd<'a>| r.u32().map(|v| v as usize);
    Some(match (prid >> 26) & 0x1F {
        0x1 => Val::Empty,
        0x2 => Val::Bool(prid >> 31 == 1),
        0x3 => Val::Int(u64::from(r.u8()?)),
        0x4 => Val::Int(u64::from(r.u16()?)),
        0x5 => Val::Int(u64::from(r.u32()?)),
        0x6 => Val::Int(r.u64()?),
        0x7 => {
            let n = count(r)?;
            Val::Bytes(r.bytes(n)?)
        }
        0x8 => Val::Objects(take(&s.oids, &mut s.oi, 1)?),
        0x9 => {
            let n = count(r)?;
            Val::Objects(take(&s.oids, &mut s.oi, n)?)
        }
        0xA => Val::Spaces(take(&s.osids, &mut s.si, 1)?),
        0xB => {
            let n = count(r)?;
            Val::Spaces(take(&s.osids, &mut s.si, n)?)
        }
        0xC => Val::Contexts(take(&s.ctxs, &mut s.ci, 1)?),
        0xD => {
            let n = count(r)?;
            Val::Contexts(take(&s.ctxs, &mut s.ci, n)?)
        }
        0x10 => {
            let n = count(r)?;
            if n == 0 {
                Val::Sets(Vec::new())
            } else {
                // Element type, always PropertySet.
                let _ = r.u32()?;
                if n > r.remaining() / 2 {
                    return None;
                }
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(set(r, s, depth + 1)?);
                }
                Val::Sets(v)
            }
        }
        0x11 => Val::Set(set(r, s, depth + 1)?),
        _ => return None,
    })
}

/// Property IDs (MS-ONE 2.1.12) without their type bits.
pub mod pid {
    pub const LAST_MODIFIED_TIME: u32 = 0x1D7A;
    pub const LAST_MODIFIED_TIMESTAMP: u32 = 0x1D77;
    pub const CREATION_TIMESTAMP: u32 = 0x1D09;
    pub const TOPOLOGY_CREATION_TIMESTAMP: u32 = 0x1C65;
    pub const AUTHOR: u32 = 0x1D75;
    pub const AUTHOR_ORIGINAL: u32 = 0x1D78;
    pub const AUTHOR_MOST_RECENT: u32 = 0x1D79;
    pub const CACHED_TITLE_STRING: u32 = 0x1CF3;
    pub const CACHED_TITLE_STRING_FROM_PAGE: u32 = 0x1D3C;
    pub const RICH_EDIT_TEXT_UNICODE: u32 = 0x1C22;
    pub const TEXT_EXTENDED_ASCII: u32 = 0x3498;
    pub const WZ_HYPERLINK_URL: u32 = 0x1E20;
    pub const EMBEDDED_FILE_NAME: u32 = 0x1D9C;
    pub const SOURCE_FILEPATH: u32 = 0x1D9D;
    pub const IMAGE_FILENAME: u32 = 0x1DD7;
    pub const IMAGE_ALT_TEXT: u32 = 0x1E58;
    pub const CHILD_GRAPH_SPACE_ELEMENT_NODES: u32 = 0x1D63;
    pub const SECTION_DISPLAY_NAME: u32 = 0x349B;
    pub const FOLDER_CHILD_FILENAME: u32 = 0x1D6B;
    pub const NOTEBOOK_ELEMENT_ORDERING_ID: u32 = 0x1CB9;
    pub const FILE_IDENTITY_GUID: u32 = 0x1D94;
    pub const PAGE_LEVEL: u32 = 0x1DFF;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn property_set_with_references_and_nesting() {
        let g = Guid([7; 16]);
        let table: IdTable = [(1u32, g)].into_iter().collect();
        let mut d = Vec::new();
        // OIDs: 2 entries, OSIDs absent.
        d.extend((2u32 | 1 << 31).to_le_bytes());
        d.extend((0x0100u32 | 5).to_le_bytes()); // n=5, index 1
        d.extend((0x0900u32 | 1).to_le_bytes()); // index 9: unresolved
        d.extend(4u16.to_le_bytes());
        d.extend(0x1C00_1C22u32.to_le_bytes()); // text
        d.extend(0x2400_1C1Fu32.to_le_bytes()); // array of OIDs
        d.extend(0x8800_1C04u32.to_le_bytes()); // bool true
        d.extend(0x4400_0001u32.to_le_bytes()); // nested set (type 0x11)
        d.extend(4u32.to_le_bytes());
        d.extend(b"H\0i\0");
        d.extend(2u32.to_le_bytes());
        d.extend(1u16.to_le_bytes()); // nested: one property
        d.extend(0x1400_1D7Au32.to_le_bytes());
        d.extend(42u32.to_le_bytes());
        let p = parse(&d, &table).unwrap();
        assert_eq!(p.bytes(pid::RICH_EDIT_TEXT_UNICODE), Some(&b"H\0i\0"[..]));
        match p.get(0x1C1F).unwrap() {
            Val::Objects(o) => assert_eq!(o, &vec![Some(ExGuid { guid: g, n: 5 }), None]),
            v => panic!("{v:?}"),
        }
        assert!(matches!(p.get(0x1C04), Some(Val::Bool(true))));
        match p.get(1).unwrap() {
            Val::Set(s) => assert_eq!(s.int(pid::LAST_MODIFIED_TIME), Some(42)),
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn truncated_data_is_rejected() {
        let mut d = Vec::new();
        d.extend((1u32 << 31).to_le_bytes());
        d.extend(1u16.to_le_bytes());
        d.extend(0x1C00_1C22u32.to_le_bytes());
        d.extend(100u32.to_le_bytes());
        assert!(parse(&d, &IdTable::new()).is_none());
        // OID stream shorter than the references in the set.
        let mut d = Vec::new();
        d.extend((1u32 << 31).to_le_bytes());
        d.extend(1u16.to_le_bytes());
        d.extend(0x2000_1C1Fu32.to_le_bytes());
        assert!(parse(&d, &IdTable::new()).is_none());
    }
}
