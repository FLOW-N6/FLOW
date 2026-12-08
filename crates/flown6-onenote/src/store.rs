//! The revision store file (MS-ONESTORE 2.3, 2.4): header, file node lists and the transaction
//! log. Everything here is about locating structures; what they mean is in [`crate::space`].

use crate::bytes::{ExGuid, Guid, Rd, slice};
use crate::{Error, Kind};
use std::collections::{HashMap, HashSet};

/// `guidFileType` of a section (`.one`).
pub const GUID_ONE: Guid = Guid::from_fields(
    0x7B5C_52E4,
    0xD88C,
    0x4DA7,
    [0xAE, 0xB1, 0x53, 0x78, 0xD0, 0x29, 0x96, 0xD3],
);
/// `guidFileType` of a table of contents (`.onetoc2`).
pub const GUID_ONETOC2: Guid = Guid::from_fields(
    0x43FF_2FA1,
    0xEFD9,
    0x4C76,
    [0x9E, 0xE2, 0x10, 0xEA, 0x57, 0x22, 0x76, 0x5F],
);
/// `guidFileFormat` of the revision store file format.
pub const GUID_FORMAT: Guid = Guid::from_fields(
    0x109A_DD3F,
    0x911B,
    0x49F5,
    [0xA5, 0xD0, 0x17, 0x91, 0xED, 0xC8, 0xAE, 0xD8],
);
/// `guidFileFormat` of the alternative packaging (MS-ONESTORE 2.8, MS-FSSHTTPB inside), as
/// written by OneNote when sections are synchronised through SharePoint/OneDrive.
pub const GUID_PACKAGING: Guid = Guid::from_fields(
    0x638D_E92F,
    0xA6D4,
    0x4BC1,
    [0x9A, 0x36, 0xB3, 0xFC, 0x25, 0x11, 0xA5, 0xB7],
);
/// Header and footer of a file data store object (embedded files, MS-ONESTORE 2.6.13).
pub const GUID_FILE_DATA_HEADER: Guid = Guid::from_fields(
    0xBDE3_16E7,
    0x2665,
    0x4511,
    [0xA4, 0xC4, 0x8D, 0x4D, 0x0B, 0x7A, 0x9E, 0xAC],
);
pub const GUID_FILE_DATA_FOOTER: Guid = Guid::from_fields(
    0x71FB_A722,
    0x0F79,
    0x4A0B,
    [0xBB, 0x13, 0x89, 0x92, 0x56, 0x42, 0x6B, 0x24],
);

/// Size of the header.
pub const HEADER_LEN: u64 = 1024;
const FRAGMENT_MAGIC: u64 = 0xA456_7AB1_F5F7_F4C4;
const FRAGMENT_FOOTER: u64 = 0x8BC2_15C3_8233_BA4B;
/// Lists and fragments read per file at most (a loop in damaged data ends here).
const MAX_FRAGMENTS: usize = 200_000;
/// File nodes per list at most.
const MAX_NODES: usize = 4_000_000;

/// A reference to a range of the file (FileChunkReference): `(offset, length)`.
pub type Fcr = (u64, u64);

/// "Nothing" (fcrNil: offset all ones) or empty (fcrZero).
pub fn fcr_is_nil((stp, cb): Fcr) -> bool {
    cb == 0 || stp == u64::MAX || stp == u64::from(u32::MAX)
}

/// The file header (MS-ONESTORE 2.3.1), the values FLOW reports or needs.
#[derive(Debug, Clone)]
pub struct Header {
    pub kind: Kind,
    pub file: Guid,
    pub ancestor: Guid,
    pub file_version: Guid,
    pub generation: u64,
    /// ffvLastCodeThatWroteToThisFile, ffvOldestCodeThatHasWrittenToThisFile,
    /// ffvNewestCodeThatHasWrittenToThisFile.
    pub ffv: [u32; 3],
    pub expected_len: u64,
    pub root: Fcr,
    pub transaction_log: Fcr,
    pub transactions: u32,
    pub hashed_chunks: Fcr,
    pub free_chunks: Fcr,
    pub needs_defrag: bool,
    pub repaired: bool,
}

/// Kind and packaging from the first 64 bytes: `(kind, alternative packaging)`.
pub fn detect(head: &[u8]) -> Option<(Kind, bool)> {
    let mut r = Rd::new(head);
    let kind = match r.guid()? {
        g if g == GUID_ONE => Kind::Section,
        g if g == GUID_ONETOC2 => Kind::Toc,
        _ => return None,
    };
    r.bytes(32)?;
    match r.guid()? {
        g if g == GUID_FORMAT => Some((kind, false)),
        g if g == GUID_PACKAGING => Some((kind, true)),
        _ => None,
    }
}

impl Header {
    pub fn parse(data: &[u8]) -> Result<Header, Error> {
        let (kind, packaged) = detect(data).ok_or(Error::NotOneNote)?;
        if packaged {
            return Err(Error::Unsupported(
                "alternative packaging (MS-FSSHTTPB), as synchronised through SharePoint/OneDrive",
            ));
        }
        let h = data
            .get(..HEADER_LEN as usize)
            .ok_or(Error::Format("header shorter than 1024 bytes".into()))?;
        let at = |off: usize| Rd { d: h, pos: off };
        let u32_at = |off: usize| at(off).u32().unwrap_or(0);
        let u64_at = |off: usize| at(off).u64().unwrap_or(0);
        let guid_at = |off: usize| at(off).guid().unwrap_or_default();
        let fcr64x32 = |off: usize| {
            let mut r = at(off);
            (r.u64().unwrap_or(0), u64::from(r.u32().unwrap_or(0)))
        };
        Ok(Header {
            kind,
            file: guid_at(16),
            ancestor: guid_at(128),
            file_version: guid_at(212),
            generation: u64_at(228),
            ffv: [u32_at(64), u32_at(68), u32_at(72)],
            expected_len: u64_at(196),
            hashed_chunks: fcr64x32(148),
            transaction_log: fcr64x32(160),
            root: fcr64x32(172),
            free_chunks: fcr64x32(184),
            transactions: u32_at(96),
            needs_defrag: h[124] != 0,
            repaired: h[125] != 0,
        })
    }
}

/// A file node (MS-ONESTORE 2.4.3) with its optional reference and the rest of its data.
#[derive(Debug, Clone)]
pub struct Node<'a> {
    pub id: u16,
    /// 0: no reference, 1: reference to data, 2: reference to a file node list.
    pub base: u8,
    pub fcr: Option<Fcr>,
    pub body: &'a [u8],
}

impl<'a> Node<'a> {
    pub fn rd(&self) -> Rd<'a> {
        Rd::new(self.body)
    }
}

/// File node IDs (MS-ONESTORE 2.4.3).
pub mod id {
    pub const OBJECT_SPACE_MANIFEST_ROOT: u16 = 0x004;
    pub const OBJECT_SPACE_MANIFEST_LIST_REF: u16 = 0x008;
    pub const OBJECT_SPACE_MANIFEST_LIST_START: u16 = 0x00C;
    pub const REVISION_MANIFEST_LIST_REF: u16 = 0x010;
    pub const REVISION_MANIFEST_LIST_START: u16 = 0x014;
    pub const REVISION_MANIFEST_START4: u16 = 0x01B;
    pub const REVISION_MANIFEST_END: u16 = 0x01C;
    pub const REVISION_MANIFEST_START6: u16 = 0x01E;
    pub const REVISION_MANIFEST_START7: u16 = 0x01F;
    pub const GLOBAL_ID_TABLE_START: u16 = 0x021;
    pub const GLOBAL_ID_TABLE_START2: u16 = 0x022;
    pub const GLOBAL_ID_TABLE_ENTRY: u16 = 0x024;
    pub const GLOBAL_ID_TABLE_ENTRY2: u16 = 0x025;
    pub const GLOBAL_ID_TABLE_ENTRY3: u16 = 0x026;
    pub const GLOBAL_ID_TABLE_END: u16 = 0x028;
    pub const OBJECT_DECLARATION_WITH_REF_COUNT: u16 = 0x02D;
    pub const OBJECT_DECLARATION_WITH_REF_COUNT2: u16 = 0x02E;
    pub const OBJECT_REVISION_WITH_REF_COUNT: u16 = 0x041;
    pub const OBJECT_REVISION_WITH_REF_COUNT2: u16 = 0x042;
    pub const ROOT_OBJECT_REFERENCE2: u16 = 0x059;
    pub const ROOT_OBJECT_REFERENCE3: u16 = 0x05A;
    pub const REVISION_ROLE_DECLARATION: u16 = 0x05C;
    pub const REVISION_ROLE_AND_CONTEXT_DECLARATION: u16 = 0x05D;
    pub const OBJECT_DECLARATION_FILE_DATA3_REF_COUNT: u16 = 0x072;
    pub const OBJECT_DECLARATION_FILE_DATA3_LARGE_REF_COUNT: u16 = 0x073;
    pub const OBJECT_DATA_ENCRYPTION_KEY_V2: u16 = 0x07C;
    pub const FILE_DATA_STORE_LIST_REF: u16 = 0x090;
    pub const FILE_DATA_STORE_OBJECT_REF: u16 = 0x094;
    pub const OBJECT_DECLARATION2_REF_COUNT: u16 = 0x0A4;
    pub const OBJECT_DECLARATION2_LARGE_REF_COUNT: u16 = 0x0A5;
    pub const OBJECT_GROUP_LIST_REF: u16 = 0x0B0;
    pub const OBJECT_GROUP_START: u16 = 0x0B4;
    pub const OBJECT_GROUP_END: u16 = 0x0B8;
    pub const READ_ONLY_OBJECT_DECLARATION2_REF_COUNT: u16 = 0x0C4;
    pub const READ_ONLY_OBJECT_DECLARATION2_LARGE_REF_COUNT: u16 = 0x0C5;
    pub const CHUNK_TERMINATOR: u16 = 0x0FF;
}

/// Reads file node lists of one file.
pub struct Store<'a> {
    pub data: &'a [u8],
    /// Committed node count per list (FileNodeListID) from the transaction log.
    counts: HashMap<u32, u32>,
    fragments_read: usize,
    pub warnings: Vec<String>,
}

impl<'a> Store<'a> {
    pub fn new(data: &'a [u8], h: &Header) -> Store<'a> {
        let mut s = Store {
            data,
            counts: HashMap::new(),
            fragments_read: 0,
            warnings: Vec::new(),
        };
        s.read_transaction_log(h.transaction_log, h.transactions);
        s
    }

    fn warn(&mut self, w: String) {
        if self.warnings.len() < 50 && !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }

    /// Transaction log (MS-ONESTORE 2.3.3): node counts of the lists after the committed
    /// transactions. Nodes past those counts were written but never committed.
    fn read_transaction_log(&mut self, mut fcr: Fcr, transactions: u32) {
        let mut done = 0u32;
        let mut seen = HashSet::new();
        while done < transactions && !fcr_is_nil(fcr) && seen.insert(fcr.0) {
            let Some(frag) = slice(self.data, fcr.0, fcr.1).filter(|f| f.len() >= 12) else {
                self.warn("transaction log outside the file".into());
                return;
            };
            let entries = (frag.len() - 12) / 8;
            let mut r = Rd::new(frag);
            for _ in 0..entries {
                let (Some(src), Some(sw)) = (r.u32(), r.u32()) else {
                    return;
                };
                if src == 1 {
                    done += 1;
                    if done >= transactions {
                        return;
                    }
                } else if src != 0 {
                    self.counts.insert(src, sw);
                }
            }
            let mut n = Rd::new(&frag[frag.len() - 12..]);
            fcr = (n.u64().unwrap_or(u64::MAX), u64::from(n.u32().unwrap_or(0)));
        }
    }

    /// All nodes of the file node list starting at `fcr`, across its fragments.
    pub fn list(&mut self, fcr: Fcr) -> Vec<Node<'a>> {
        let mut out = Vec::new();
        let mut next = fcr;
        let mut seen = HashSet::new();
        let mut list_id: Option<u32> = None;
        let mut limit = usize::MAX;
        while !fcr_is_nil(next) && seen.insert(next.0) {
            self.fragments_read += 1;
            if self.fragments_read > MAX_FRAGMENTS {
                self.warn("too many file node list fragments; reading stopped".into());
                break;
            }
            let Some(frag) = slice(self.data, next.0, next.1).filter(|f| f.len() >= 36) else {
                self.warn(format!("file node list at {:#x} outside the file", next.0));
                break;
            };
            let mut r = Rd::new(frag);
            let magic = r.u64().unwrap_or(0);
            let id = r.u32().unwrap_or(0);
            let _seq = r.u32();
            let tail = frag.len() - 20;
            let footer = Rd::new(&frag[frag.len() - 8..]).u64().unwrap_or(0);
            if magic != FRAGMENT_MAGIC || footer != FRAGMENT_FOOTER {
                self.warn(format!("damaged file node list at {:#x}", next.0));
                break;
            }
            if list_id.is_none() {
                list_id = Some(id);
                if let Some(&c) = self.counts.get(&id) {
                    limit = c as usize;
                }
            }
            let mut terminated = false;
            while r.pos + 4 <= tail && out.len() < limit.min(MAX_NODES) {
                let start = r.pos;
                let Some(h) = r.u32() else { break };
                if h == 0 {
                    break;
                }
                let nid = (h & 0x3FF) as u16;
                let size = ((h >> 10) & 0x1FFF) as usize;
                if nid == id::CHUNK_TERMINATOR {
                    terminated = true;
                    break;
                }
                if size < 4 || start + size > tail {
                    self.warn(format!("damaged file node in list {id} at {:#x}", next.0));
                    break;
                }
                let stp_fmt = (h >> 23) & 3;
                let cb_fmt = (h >> 25) & 3;
                let base = ((h >> 27) & 0xF) as u8;
                let mut b = Rd::new(&frag[start + 4..start + size]);
                let fcr = if base == 1 || base == 2 {
                    let stp = match stp_fmt {
                        0 => b.u64(),
                        1 => b.u32().map(u64::from),
                        2 => b.u16().map(|v| u64::from(v) * 8),
                        _ => b.u32().map(|v| u64::from(v) * 8),
                    };
                    let cb = match cb_fmt {
                        0 => b.u32().map(u64::from),
                        1 => b.u64(),
                        2 => b.u8().map(|v| u64::from(v) * 8),
                        _ => b.u16().map(|v| u64::from(v) * 8),
                    };
                    match (stp, cb) {
                        (Some(s), Some(c)) => Some((s, c)),
                        _ => {
                            self.warn(format!("file node {nid:#x} too short"));
                            r.pos = start + size;
                            continue;
                        }
                    }
                } else {
                    None
                };
                out.push(Node {
                    id: nid,
                    base,
                    fcr,
                    body: &b.d[b.pos..],
                });
                r.pos = start + size;
            }
            if out.len() >= limit {
                break;
            }
            let _ = terminated;
            let mut n = Rd::new(&frag[tail..tail + 12]);
            next = (n.u64().unwrap_or(u64::MAX), u64::from(n.u32().unwrap_or(0)));
        }
        out
    }
}

/// An ExtendedGUID from the start of a node body.
pub fn exguid_of(n: &Node<'_>) -> Option<ExGuid> {
    n.rd().exguid()
}
