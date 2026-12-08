//! Object spaces, revisions and objects (MS-ONESTORE 2.1, 2.5): what the file node lists of one
//! object space declare, kept per revision so that the current state and earlier ones can both
//! be read.

use crate::bytes::{ExGuid, Rd, slice, utf16};
use crate::props::{self, IdTable, PropSet, resolve};
use crate::store::{Fcr, Node, Store, exguid_of, id};
use std::collections::HashMap;

/// What an object holds.
#[derive(Debug, Clone)]
pub enum Body<'a> {
    Props(PropSet<'a>),
    /// An embedded file by reference (ObjectDeclarationFileData3): `<ifndf>{GUID}` names a file
    /// data store object in this file, `<file>name` a file stored next to the section
    /// (`onefiles`), `<invfdo>` a file that is not there.
    FileData {
        reference: String,
        extension: String,
    },
    /// Data that is not a readable property set (encrypted or damaged).
    Unreadable,
}

#[derive(Debug, Clone)]
pub struct Object<'a> {
    pub oid: ExGuid,
    pub jcid: Option<u32>,
    pub body: Body<'a>,
}

#[derive(Debug, Clone, Default)]
pub struct Revision {
    pub rid: ExGuid,
    pub dependent: Option<ExGuid>,
    pub role: u32,
    /// Context (nil: the default context; OneNote keeps page versions in a context of their own).
    pub context: ExGuid,
    /// Creation time (only RevisionManifestStart4FND, `.onetoc2`), Unix seconds.
    pub created: Option<i64>,
    /// oid → index into [`Space::objects`].
    pub objects: HashMap<ExGuid, usize>,
    /// (root role, oid)
    pub roots: Vec<(u32, ExGuid)>,
    table: IdTable,
}

#[derive(Debug, Clone, Default)]
pub struct Space<'a> {
    pub gosid: ExGuid,
    pub encrypted: bool,
    pub objects: Vec<Object<'a>>,
    pub revisions: Vec<Revision>,
    /// (context, revision role) → revision id last labelled with it.
    pub labels: HashMap<(ExGuid, u32), ExGuid>,
}

impl<'a> Space<'a> {
    /// Reads the object space whose manifest list starts at `fcr`.
    pub fn read(store: &mut Store<'a>, gosid: ExGuid, fcr: Fcr) -> Space<'a> {
        let mut sp = Space {
            gosid,
            ..Space::default()
        };
        let nodes = store.list(fcr);
        let mut rev_lists = Vec::new();
        for n in &nodes {
            match n.id {
                id::REVISION_MANIFEST_LIST_REF => rev_lists.extend(n.fcr),
                id::OBJECT_DATA_ENCRYPTION_KEY_V2 => sp.encrypted = true,
                _ => {}
            }
        }
        // Only the last revision manifest list is current; earlier ones are left over from
        // rewrites and are read too (their revisions are history).
        for fcr in rev_lists {
            let nodes = store.list(fcr);
            sp.read_revisions(store, &nodes);
        }
        sp
    }

    fn read_revisions(&mut self, store: &mut Store<'a>, nodes: &[Node<'a>]) {
        let mut cur: Option<Revision> = None;
        let mut table = IdTable::new();
        let mut building: Option<IdTable> = None;
        for n in nodes {
            let mut r = n.rd();
            match n.id {
                id::REVISION_MANIFEST_START4
                | id::REVISION_MANIFEST_START6
                | id::REVISION_MANIFEST_START7 => {
                    if let Some(rev) = cur.take() {
                        self.revisions.push(rev);
                    }
                    let rid = r.exguid().unwrap_or_default();
                    let dep = r.exguid().filter(|d| !d.is_nil());
                    let mut created = None;
                    if n.id == id::REVISION_MANIFEST_START4 {
                        created = r.u64().and_then(crate::bytes::filetime);
                    }
                    let role = r.u32().unwrap_or(1);
                    let _odcs = r.u16();
                    let context = if n.id == id::REVISION_MANIFEST_START7 {
                        r.exguid().unwrap_or_default()
                    } else {
                        ExGuid::default()
                    };
                    self.labels.insert((context, role), rid);
                    // A revision starts with the table of the one it depends on (2.5.3).
                    table = dep
                        .and_then(|d| self.revision(&d))
                        .map(|d| d.table.clone())
                        .unwrap_or_default();
                    cur = Some(Revision {
                        rid,
                        dependent: dep,
                        role,
                        context,
                        created,
                        ..Revision::default()
                    });
                }
                id::REVISION_MANIFEST_END => {
                    if let Some(mut rev) = cur.take() {
                        rev.table = table.clone();
                        self.revisions.push(rev);
                    }
                }
                id::GLOBAL_ID_TABLE_START | id::GLOBAL_ID_TABLE_START2 => {
                    building = Some(IdTable::new());
                }
                id::GLOBAL_ID_TABLE_ENTRY => {
                    if let (Some(t), Some(i), Some(g)) = (building.as_mut(), r.u32(), r.guid()) {
                        t.insert(i, g);
                    }
                }
                id::GLOBAL_ID_TABLE_ENTRY2 => {
                    let dep = self.dependent_table(cur.as_ref());
                    if let (Some(t), Some(from), Some(to)) = (building.as_mut(), r.u32(), r.u32())
                        && let Some(g) = dep.get(&from)
                    {
                        t.insert(to, *g);
                    }
                }
                id::GLOBAL_ID_TABLE_ENTRY3 => {
                    let dep = self.dependent_table(cur.as_ref());
                    if let (Some(t), Some(from), Some(count), Some(to)) =
                        (building.as_mut(), r.u32(), r.u32(), r.u32())
                    {
                        for k in 0..count.min(1 << 20) {
                            if let Some(g) = from.checked_add(k).and_then(|i| dep.get(&i)) {
                                t.insert(to.saturating_add(k), *g);
                            }
                        }
                    }
                }
                id::GLOBAL_ID_TABLE_END => {
                    if let Some(t) = building.take() {
                        table = t;
                    }
                }
                id::OBJECT_GROUP_LIST_REF => {
                    if let (Some(fcr), Some(rev)) = (n.fcr, cur.as_mut()) {
                        let group = store.list(fcr);
                        Self::read_group(store.data, &group, &mut self.objects, rev);
                    }
                }
                id::ROOT_OBJECT_REFERENCE3 => {
                    if let (Some(oid), Some(role), Some(rev)) = (r.exguid(), r.u32(), cur.as_mut())
                    {
                        rev.roots.push((role, oid));
                    }
                }
                id::ROOT_OBJECT_REFERENCE2 => {
                    if let (Some(c), Some(role), Some(rev)) =
                        (r.compact_id(), r.u32(), cur.as_mut())
                        && let Some(oid) = resolve(&table, c)
                    {
                        rev.roots.push((role, oid));
                    }
                }
                id::REVISION_ROLE_DECLARATION | id::REVISION_ROLE_AND_CONTEXT_DECLARATION => {
                    if let (Some(rid), Some(role)) = (r.exguid(), r.u32()) {
                        let context = if n.id == id::REVISION_ROLE_AND_CONTEXT_DECLARATION {
                            r.exguid().unwrap_or_default()
                        } else {
                            ExGuid::default()
                        };
                        self.labels.insert((context, role), rid);
                    }
                }
                _ => {
                    if let Some(rev) = cur.as_mut()
                        && let Some(o) = declaration(store.data, n, &table)
                    {
                        rev.objects.insert(o.oid, self.objects.len());
                        self.objects.push(o);
                    }
                }
            }
        }
        if let Some(mut rev) = cur.take() {
            rev.table = table;
            self.revisions.push(rev);
        }
    }

    fn dependent_table(&self, cur: Option<&Revision>) -> IdTable {
        cur.and_then(|c| c.dependent)
            .and_then(|d| self.revision(&d))
            .map(|r| r.table.clone())
            .unwrap_or_default()
    }

    /// Object group list (2.5.33): its own global ID table, then the declarations.
    fn read_group(
        data: &'a [u8],
        nodes: &[Node<'a>],
        objects: &mut Vec<Object<'a>>,
        rev: &mut Revision,
    ) {
        let mut table = IdTable::new();
        let mut building: Option<IdTable> = None;
        for n in nodes {
            let mut r = n.rd();
            match n.id {
                id::GLOBAL_ID_TABLE_START | id::GLOBAL_ID_TABLE_START2 => {
                    building = Some(IdTable::new())
                }
                id::GLOBAL_ID_TABLE_ENTRY => {
                    if let (Some(t), Some(i), Some(g)) = (building.as_mut(), r.u32(), r.guid()) {
                        t.insert(i, g);
                    }
                }
                id::GLOBAL_ID_TABLE_END => {
                    if let Some(t) = building.take() {
                        table = t;
                    }
                }
                id::OBJECT_GROUP_START | id::OBJECT_GROUP_END => {}
                _ => {
                    if let Some(o) = declaration(data, n, &table) {
                        rev.objects.insert(o.oid, objects.len());
                        objects.push(o);
                    }
                }
            }
        }
    }

    pub fn revision(&self, rid: &ExGuid) -> Option<&Revision> {
        self.revisions.iter().rev().find(|r| r.rid == *rid)
    }

    /// The revision of the default context currently labelled with `role` (1: content),
    /// falling back to the last revision of that role in the default context.
    pub fn current(&self, role: u32) -> Option<&Revision> {
        let nil = ExGuid::default();
        self.labels
            .get(&(nil, role))
            .and_then(|rid| self.revision(rid))
            .or_else(|| {
                self.revisions
                    .iter()
                    .rev()
                    .find(|r| r.role == role && r.context == nil)
            })
    }

    /// Revision chain from `rev` through its dependencies (at most 4096, against loops).
    pub fn chain<'s>(&'s self, rev: &'s Revision) -> Vec<&'s Revision> {
        let mut out = vec![rev];
        let mut cur = rev;
        while let Some(d) = cur.dependent {
            match self.revision(&d) {
                Some(r) if out.len() < 4096 && !out.iter().any(|x| x.rid == r.rid) => {
                    out.push(r);
                    cur = r;
                }
                _ => break,
            }
        }
        out
    }

    /// The object `oid` as seen from the revision chain `chain`.
    pub fn lookup(&self, chain: &[&Revision], oid: &ExGuid) -> Option<&Object<'a>> {
        chain
            .iter()
            .find_map(|r| r.objects.get(oid))
            .and_then(|&i| self.objects.get(i))
    }

    /// Roots of a role along a chain (the newest revision that declares any).
    pub fn root(&self, chain: &[&Revision], role: u32) -> Option<ExGuid> {
        chain.iter().find_map(|r| {
            r.roots
                .iter()
                .rev()
                .find(|(ro, _)| *ro == role)
                .map(|(_, o)| *o)
        })
    }

    /// JCID of an object, from its declaration (object revisions carry none).
    pub fn jcid(&self, oid: &ExGuid) -> Option<u32> {
        self.objects
            .iter()
            .find(|o| o.oid == *oid && o.jcid.is_some())
            .and_then(|o| o.jcid)
    }
}

/// An object declaration or object revision node; `None` for other nodes.
fn declaration<'a>(data: &'a [u8], n: &Node<'a>, table: &IdTable) -> Option<Object<'a>> {
    let mut r = n.rd();
    let (oid, jcid) = match n.id {
        id::OBJECT_DECLARATION_WITH_REF_COUNT | id::OBJECT_DECLARATION_WITH_REF_COUNT2 => {
            let oid = r.compact_id()?;
            let bits = r.u16()?;
            // jci: index into the JCID with IsPropertySet (2.6.15).
            (oid, Some(0x0002_0000 | u32::from(bits & 0x3FF)))
        }
        id::OBJECT_REVISION_WITH_REF_COUNT | id::OBJECT_REVISION_WITH_REF_COUNT2 => {
            (r.compact_id()?, None)
        }
        id::OBJECT_DECLARATION2_REF_COUNT
        | id::OBJECT_DECLARATION2_LARGE_REF_COUNT
        | id::READ_ONLY_OBJECT_DECLARATION2_REF_COUNT
        | id::READ_ONLY_OBJECT_DECLARATION2_LARGE_REF_COUNT => {
            let oid = r.compact_id()?;
            (oid, Some(r.u32()?))
        }
        id::OBJECT_DECLARATION_FILE_DATA3_REF_COUNT
        | id::OBJECT_DECLARATION_FILE_DATA3_LARGE_REF_COUNT => {
            let oid = r.compact_id()?;
            let jcid = r.u32()?;
            if n.id == id::OBJECT_DECLARATION_FILE_DATA3_REF_COUNT {
                r.u8()?;
            } else {
                r.u32()?;
            }
            let reference = string_in_storage(&mut r)?;
            let extension = string_in_storage(&mut r).unwrap_or_default();
            return Some(Object {
                oid: resolve(table, oid)?,
                jcid: Some(jcid),
                body: Body::FileData {
                    reference,
                    extension,
                },
            });
        }
        _ => return None,
    };
    let oid: ExGuid = resolve(table, oid)?;
    let body = n
        .fcr
        .and_then(|(stp, cb)| slice(data, stp, cb))
        .and_then(|d| props::parse(d, table))
        .map_or(Body::Unreadable, Body::Props);
    Some(Object { oid, jcid, body })
}

/// StringInStorageBuffer (2.2.3): count of UTF-16 code units, then the text.
fn string_in_storage(r: &mut Rd<'_>) -> Option<String> {
    let n = r.u32()? as usize;
    Some(utf16(r.bytes(n.checked_mul(2)?)?))
}

/// The gosid of an ObjectSpaceManifestListReferenceFND.
pub fn gosid_of(n: &Node<'_>) -> Option<ExGuid> {
    exguid_of(n)
}
