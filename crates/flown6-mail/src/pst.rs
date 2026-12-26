//! PST and OST (MS-PST) through `outlook-pst`: folders from the root folder down (also
//! "Recoverable Items" of an OST, which lies outside the IPM subtree), every message of every
//! normal folder, recipients, attachments and embedded messages.
//!
//! The reader has no write handle (`read_from`), so the crate's crash-recovery and allocation
//! map code cannot touch the file. Every message is read under `catch_unwind`: a broken node
//! costs that message, not the store.

use crate::mapi::{self, Prop, Props};
use crate::{Attachment, Item, Locator, MailError, ReadSeek, Recipient, Result, Summary};
use outlook_pst::ltp::prop_context::PropertyValue;
use outlook_pst::ltp::table_context::TableContext;
use outlook_pst::messaging::attachment::{Attachment as _, AttachmentData};
use outlook_pst::messaging::message::Message as _;
use outlook_pst::messaging::store::{EntryId, Store as _};
use outlook_pst::ndb::node_id::{NodeId, NodeIdType};
use std::io::SeekFrom;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

/// `NID_ROOT_FOLDER`.
const ROOT_FOLDER: u32 = 0x122;
/// Folder nesting deeper than this is treated as a loop.
const MAX_DEPTH: usize = 64;

/// `wVer` of the header: ANSI (14, 15) or Unicode (23, 36 = 4 KiB OST).
fn is_ansi(r: &mut dyn ReadSeek) -> Result<bool> {
    let mut head = [0u8; 12];
    r.seek(SeekFrom::Start(0))?;
    r.read_exact(&mut head)?;
    r.seek(SeekFrom::Start(0))?;
    if &head[..4] != crate::PST_MAGIC {
        return Err(MailError::Format("not a PST/OST file".into()));
    }
    let ver = u16::from_le_bytes([head[10], head[11]]);
    match ver {
        14 | 15 => Ok(true),
        23 | 36 => Ok(false),
        v => Err(MailError::Format(format!("unknown PST version {v}"))),
    }
}

/// What a walk needs besides the store: the name-to-id map and the optional class filter.
struct WalkCtx<'f> {
    names: mapi::NameMap,
    /// Message class → read the item? Applied to the class in the folder's contents table
    /// before a message is opened (an item without a class there is always read).
    filter: Option<&'f dyn Fn(&str) -> bool>,
    /// Only this message (its NID) and its embedded messages; the walk ends after it. The
    /// folders' contents tables are still read to find it, but no other message is opened.
    only: Option<u32>,
}

pub fn walk(
    mut reader: Box<dyn ReadSeek>,
    filter: Option<&dyn Fn(&str) -> bool>,
    only: Option<u32>,
    on_item: &mut dyn FnMut(Item) -> bool,
) -> Result<Summary> {
    if is_ansi(reader.as_mut())? {
        ansi::walk(reader, filter, only, on_item)
    } else {
        unicode::walk(reader, filter, only, on_item)
    }
}

/// The message class of a contents table row, if the table has that column.
fn row_class(
    table: &dyn TableContext,
    row: &outlook_pst::ltp::table_context::TableRowData,
) -> Option<String> {
    let ctx = table.context();
    let col = ctx
        .columns()
        .iter()
        .position(|c| c.prop_id() == mapi::MESSAGE_CLASS)?;
    let values = row.columns(ctx).ok()?;
    let v = values.get(col)?.as_ref()?;
    match table.read_column(v, ctx.columns()[col].prop_type()).ok()? {
        PropertyValue::Unicode(s) => Some(String::from_utf16_lossy(s.buffer())),
        PropertyValue::String8(s) => Some(String::from_utf8_lossy(s.buffer()).into_owned()),
        _ => None,
    }
}

pub fn attachment_data(
    mut reader: Box<dyn ReadSeek>,
    message: u32,
    attachment: u32,
) -> Result<Vec<u8>> {
    if is_ansi(reader.as_mut())? {
        ansi::attachment_data(reader, message, attachment)
    } else {
        unicode::attachment_data(reader, message, attachment)
    }
}

fn io_err(e: impl std::fmt::Display) -> MailError {
    MailError::Format(e.to_string())
}

/// Converts a property value; `Object` (sub-node) and `Null` are dropped.
fn prop(v: &PropertyValue) -> Option<Prop> {
    use PropertyValue as V;
    Some(match v {
        V::Integer16(x) => Prop::Int(i64::from(*x)),
        V::Integer32(x) => Prop::Int(i64::from(*x)),
        V::Integer64(x) | V::Currency(x) => Prop::Int(*x),
        V::Floating32(x) => Prop::Float(f64::from(*x)),
        V::Floating64(x) | V::FloatingTime(x) => Prop::Float(*x),
        V::ErrorCode(_) => return None,
        V::Boolean(b) => Prop::Bool(*b),
        V::String8(s) => Prop::Text8(s.buffer().to_vec()),
        V::Unicode(s) => Prop::Text(String::from_utf16_lossy(s.buffer())),
        V::Time(t) => Prop::Time(*t),
        V::Binary(b) => Prop::Bytes(b.buffer().to_vec()),
        V::Guid(_) => return None,
        V::MultipleInteger16(v) => {
            Prop::Multi(v.iter().map(|x| Prop::Int(i64::from(*x))).collect())
        }
        V::MultipleInteger32(v) => {
            Prop::Multi(v.iter().map(|x| Prop::Int(i64::from(*x))).collect())
        }
        V::MultipleInteger64(v) | V::MultipleCurrency(v) => {
            Prop::Multi(v.iter().map(|x| Prop::Int(*x)).collect())
        }
        V::MultipleTime(v) => Prop::Multi(v.iter().map(|x| Prop::Time(*x)).collect()),
        V::MultipleString8(v) => {
            Prop::Multi(v.iter().map(|s| Prop::Text8(s.buffer().to_vec())).collect())
        }
        V::MultipleUnicode(v) => Prop::Multi(
            v.iter()
                .map(|s| Prop::Text(String::from_utf16_lossy(s.buffer())))
                .collect(),
        ),
        V::MultipleBinary(v) => {
            Prop::Multi(v.iter().map(|b| Prop::Bytes(b.buffer().to_vec())).collect())
        }
        _ => return None,
    })
}

fn props_of<'a>(it: impl Iterator<Item = (&'a u16, &'a PropertyValue)>, skip: &[u16]) -> Props {
    let mut p = Props::default();
    for (id, v) in it {
        if skip.contains(id) {
            continue;
        }
        if let Some(x) = prop(v) {
            p.insert(*id, x);
        }
    }
    p.strip_subject_marker();
    p.resolve_code_page();
    p
}

/// Rows of a table as property maps (recipient and attachment tables), and how many rows could
/// not be read.
fn table_rows(table: &dyn TableContext) -> (Vec<(u32, Props)>, usize) {
    let ctx = table.context();
    let cols = ctx.columns();
    let mut unreadable = 0;
    let rows = table
        .rows_matrix()
        .filter_map(|row| {
            let Ok(values) = row.columns(ctx) else {
                unreadable += 1;
                return None;
            };
            let mut p = Props::default();
            for (col, v) in cols.iter().zip(values) {
                let Some(v) = v else { continue };
                if let Ok(val) = table.read_column(&v, col.prop_type())
                    && let Some(x) = prop(&val)
                {
                    p.insert(col.prop_id(), x);
                }
            }
            Some((u32::from(row.id()), p))
        })
        .collect();
    (rows, unreadable)
}

fn recipients(
    table: Option<&Rc<dyn TableContext>>,
    code_page: Option<u32>,
) -> (Vec<Recipient>, usize) {
    let Some(t) = table else {
        return (Vec::new(), 0);
    };
    let (rows, unreadable) = table_rows(t.as_ref());
    let list = rows
        .into_iter()
        .map(|(_, mut p)| {
            p.code_page = code_page;
            Recipient {
                kind: p
                    .int(mapi::RECIPIENT_TYPE)
                    .and_then(|k| i32::try_from(k).ok()),
                name: p.text(mapi::DISPLAY_NAME),
                address: p.text(mapi::EMAIL_ADDRESS),
                smtp: p.text(mapi::SMTP_ADDRESS),
            }
        })
        .collect();
    (list, unreadable)
}

fn panic_text(e: &(dyn std::any::Any + Send)) -> String {
    e.downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| e.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "parser panic".into())
}

/// Folder and item walk, the same for both flavors.
macro_rules! flavor {
    ($m:ident, $file:ty, $store:ty, $message:ty, $attachment:ty) => {
        mod $m {
            use super::*;

            fn open(reader: Box<dyn ReadSeek>) -> Result<Rc<$store>> {
                let file = <$file>::read_from(Box::new(reader)).map_err(io_err)?;
                <$store>::read(Rc::new(file)).map_err(io_err)
            }

            fn entry_id(store: &Rc<$store>, nid: u32) -> Result<EntryId> {
                store
                    .properties()
                    .make_entry_id(NodeId::from(nid))
                    .map_err(io_err)
            }

            pub fn walk(
                reader: Box<dyn ReadSeek>,
                filter: Option<&dyn Fn(&str) -> bool>,
                only: Option<u32>,
                on_item: &mut dyn FnMut(Item) -> bool,
            ) -> Result<Summary> {
                let store = open(reader)?;
                let mut sum = Summary::default();
                let mut stop = false;
                // Name-to-id map (NID 0x61): GUID stream 0x0002, entry stream 0x0003.
                let names = store
                    .named_property_map()
                    .ok()
                    .map(|m| {
                        let p = m.properties();
                        let bin = |id| match p.get(id) {
                            Some(PropertyValue::Binary(b)) => b.buffer().to_vec(),
                            _ => Vec::new(),
                        };
                        mapi::NameMap::parse(&bin(0x0002), &bin(0x0003))
                    })
                    .unwrap_or_default();
                let ctx = WalkCtx {
                    names,
                    filter,
                    only,
                };
                folder(
                    &store,
                    &ctx,
                    ROOT_FOLDER,
                    "",
                    0,
                    &mut sum,
                    on_item,
                    &mut stop,
                );
                if sum.folders == 0 {
                    return Err(MailError::Format(
                        sum.errors
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "root folder not readable".into()),
                    ));
                }
                Ok(sum)
            }

            #[allow(clippy::too_many_arguments)]
            fn folder(
                store: &Rc<$store>,
                ctx: &WalkCtx<'_>,
                nid: u32,
                parent: &str,
                depth: usize,
                sum: &mut Summary,
                on_item: &mut dyn FnMut(Item) -> bool,
                stop: &mut bool,
            ) {
                if *stop || depth > MAX_DEPTH {
                    return;
                }
                let opened = catch_unwind(AssertUnwindSafe(|| {
                    entry_id(store, nid).and_then(|e| store.open_folder(&e).map_err(io_err))
                }))
                .unwrap_or_else(|p| Err(MailError::Format(panic_text(p.as_ref()))));
                let f = match opened {
                    Ok(f) => f,
                    Err(e) => {
                        sum.error(format!("folder 0x{nid:X}: {e}"));
                        return;
                    }
                };
                sum.folders += 1;
                let name = f.properties().display_name().unwrap_or_default();
                let name = crate::safe_name(&name, &format!("[folder {nid:X}]"));
                // The root folder has no name of its own; its children are the top level.
                let path = if nid == ROOT_FOLDER {
                    String::new()
                } else {
                    crate::join(parent, &name)
                };
                // The tables are read under `catch_unwind` like the messages: a broken one costs
                // this folder's messages or subfolders, not the store.
                let ids = catch_unwind(AssertUnwindSafe(|| {
                    f.contents_table().map(|ct| {
                        ct.rows_matrix()
                            .filter(|r| match (ctx.filter, row_class(ct.as_ref(), r)) {
                                (Some(keep), Some(class)) => keep(&class),
                                _ => true,
                            })
                            .map(|r| u32::from(r.id()))
                            .filter(|mid| ctx.only.is_none_or(|o| o == *mid))
                            .collect::<Vec<u32>>()
                    })
                }))
                .unwrap_or_else(|p| {
                    let p = panic_text(p.as_ref());
                    sum.error(format!("{path}: message list of the folder: {p}"));
                    None
                });
                if let Some(ids) = ids {
                    for mid in ids {
                        if *stop {
                            return;
                        }
                        match catch_unwind(AssertUnwindSafe(|| message(store, ctx, mid, &path))) {
                            Ok(Ok((items, warnings, unread_nested))) => {
                                sum.unread_nested += unread_nested;
                                // The item is delivered; what is missing of it is named.
                                for w in warnings {
                                    sum.partial(w);
                                }
                                for it in items {
                                    if !crate::deliver(on_item, it, sum) {
                                        *stop = true;
                                        return;
                                    }
                                }
                            }
                            Ok(Err(e)) => sum.error(format!("{path}: message 0x{mid:X}: {e}")),
                            Err(p) => sum.error(format!(
                                "{path}: message 0x{mid:X}: {}",
                                panic_text(p.as_ref())
                            )),
                        }
                        if ctx.only.is_some() {
                            *stop = true;
                            return;
                        }
                    }
                }
                let subs = catch_unwind(AssertUnwindSafe(|| {
                    f.hierarchy_table().map(|ht| {
                        ht.rows_matrix()
                            .map(|r| u32::from(r.id()))
                            .filter(|id| {
                                matches!(NodeId::from(*id).id_type(), Ok(NodeIdType::NormalFolder))
                            })
                            .collect::<Vec<u32>>()
                    })
                }))
                .unwrap_or_else(|p| {
                    let p = panic_text(p.as_ref());
                    sum.error(format!("{path}: subfolder list of the folder: {p}"));
                    None
                });
                if let Some(subs) = subs {
                    drop(f);
                    for sub in subs {
                        folder(store, ctx, sub, &path, depth + 1, sum, on_item, stop);
                    }
                }
            }

            pub fn attachment_data(
                reader: Box<dyn ReadSeek>,
                mid: u32,
                aid: u32,
            ) -> Result<Vec<u8>> {
                let store = open(reader)?;
                let eid = entry_id(&store, mid)?;
                let read = catch_unwind(AssertUnwindSafe(|| -> Result<Vec<u8>> {
                    let m = <$message>::read(store.clone(), &eid, None).map_err(io_err)?;
                    let a = <$attachment>::read(m, NodeId::from(aid), None).map_err(io_err)?;
                    match a.data() {
                        Some(AttachmentData::Binary(b)) => Ok(b.buffer().to_vec()),
                        _ => Err(MailError::NotFound(format!(
                            "attachment 0x{aid:X} has no content"
                        ))),
                    }
                }));
                read.unwrap_or_else(|p| Err(MailError::Format(panic_text(p.as_ref()))))
            }

            /// A message and its embedded messages (attachments `afEmbeddedMessage`), what could
            /// not be read of them, and how many messages embedded in those were not read.
            fn message(
                store: &Rc<$store>,
                ctx: &WalkCtx<'_>,
                mid: u32,
                folder: &str,
            ) -> Result<(Vec<Item>, Vec<String>, usize)> {
                let eid = entry_id(store, mid)?;
                let m = <$message>::read(store.clone(), &eid, None).map_err(io_err)?;
                let mut props = props_of(m.properties().iter(), &[]);
                ctx.names.resolve(&mut props);
                let (recips, lost_recips) = recipients(m.recipient_table(), props.code_page);
                let id = format!("nid:0x{mid:08X}");
                let dir = crate::join(
                    folder,
                    &crate::item_dir_name(
                        props.text(mapi::SUBJECT).as_deref(),
                        &format!("{mid:X}"),
                    ),
                );
                let mut out = Vec::new();
                let mut atts = Vec::new();
                let mut warnings = Vec::new();
                let mut unread_nested = 0;
                // Damaged parts (attachment/recipient table, single properties): the message is
                // delivered with what is readable, the rest is named.
                for e in m.read_errors() {
                    warnings.push(format!("{dir}: message partly readable: {e}"));
                }
                if lost_recips > 0 {
                    warnings.push(format!("{dir}: {lost_recips} recipient(s) not readable"));
                }
                if let Some(at) = m.attachment_table() {
                    let (rows, lost) = table_rows(at.as_ref());
                    if lost > 0 {
                        warnings.push(format!("{dir}: {lost} attachment(s) not readable"));
                    }
                    for (index, (aid, row)) in rows.into_iter().enumerate() {
                        let read = catch_unwind(AssertUnwindSafe(|| {
                            <$attachment>::read(m.clone(), NodeId::from(aid), None)
                        }));
                        let (aprops, size, embedded) = match read {
                            Ok(Ok(a)) => {
                                let mut p = props_of(a.properties().iter(), &[mapi::ATTACH_DATA]);
                                if p.code_page.is_none() {
                                    p.code_page = props.code_page;
                                }
                                match a.data() {
                                    Some(AttachmentData::Binary(b)) => {
                                        (p, Some(b.buffer().len() as u64), None)
                                    }
                                    Some(AttachmentData::Message(em)) => {
                                        (p, None, Some(em.clone()))
                                    }
                                    None => (p, None, None),
                                }
                            }
                            // Unreadable attachment: keep the row of the table (name, size).
                            Ok(Err(e)) => {
                                warnings.push(format!("{dir}: attachment {}: {e}", index + 1));
                                (row, None, None)
                            }
                            Err(p) => {
                                warnings.push(format!(
                                    "{dir}: attachment {}: {}",
                                    index + 1,
                                    panic_text(p.as_ref())
                                ));
                                (row, None, None)
                            }
                        };
                        let is_embedded = embedded.is_some()
                            || aprops.int(mapi::ATTACH_METHOD) == Some(mapi::AF_EMBEDDED_MESSAGE);
                        atts.push(Attachment {
                            index,
                            file_name: String::new(),
                            path: String::new(),
                            props: aprops,
                            size,
                            locator: size.map(|_| Locator::Pst {
                                message: mid,
                                attachment: aid,
                            }),
                            embedded: is_embedded,
                        });
                        if let Some(em) = embedded {
                            out.push((index, em));
                        }
                    }
                }
                crate::name_attachments(&dir, &mut atts);
                let mut items = Vec::new();
                for (index, em) in out {
                    let parent_dir = atts[index].path.clone();
                    embedded_item(
                        em.as_ref(),
                        &ctx.names,
                        &id,
                        index,
                        &parent_dir,
                        folder,
                        props.code_page,
                        &mut items,
                        &mut warnings,
                        &mut unread_nested,
                    );
                }
                let mut all = vec![Item {
                    folder: folder.to_string(),
                    id,
                    dir,
                    embedded_in: None,
                    props,
                    recipients: recips,
                    attachments: atts,
                }];
                all.extend(items);
                Ok((all, warnings, unread_nested))
            }
        }
    };
}

/// An embedded message: properties, recipients and the attachment table. Its attachments'
/// content is not reachable through `outlook-pst` (the typed reader takes only top-level
/// messages), so they are listed without content.
#[allow(clippy::too_many_arguments)]
fn embedded_item(
    m: &dyn outlook_pst::messaging::message::Message,
    names: &mapi::NameMap,
    parent_id: &str,
    index: usize,
    dir: &str,
    folder: &str,
    code_page: Option<u32>,
    out: &mut Vec<Item>,
    warnings: &mut Vec<String>,
    unread_nested: &mut usize,
) {
    let mut props = props_of(m.properties().iter(), &[]);
    names.resolve(&mut props);
    if props.code_page.is_none() {
        props.code_page = code_page;
    }
    let (recips, lost_recips) = recipients(m.recipient_table(), props.code_page);
    let (rows, lost) = m
        .attachment_table()
        .map(|t| table_rows(t.as_ref()))
        .unwrap_or_default();
    if lost_recips > 0 {
        warnings.push(format!("{dir}: {lost_recips} recipient(s) not readable"));
    }
    if lost > 0 {
        warnings.push(format!("{dir}: {lost} attachment(s) not readable"));
    }
    let mut atts: Vec<Attachment> = rows
        .into_iter()
        .enumerate()
        .map(|(i, (_, p))| Attachment {
            index: i,
            file_name: String::new(),
            path: String::new(),
            embedded: p.int(mapi::ATTACH_METHOD) == Some(mapi::AF_EMBEDDED_MESSAGE),
            props: p,
            size: None,
            locator: None,
        })
        .collect();
    crate::name_attachments(dir, &mut atts);
    *unread_nested += atts.iter().filter(|a| a.embedded).count();
    out.push(Item {
        folder: folder.to_string(),
        id: format!("{parent_id}/att:{index}"),
        dir: dir.to_string(),
        embedded_in: Some(parent_id.to_string()),
        props,
        recipients: recips,
        attachments: atts,
    });
}

flavor!(
    unicode,
    outlook_pst::UnicodePstFile,
    outlook_pst::messaging::store::UnicodeStore,
    outlook_pst::messaging::message::UnicodeMessage,
    outlook_pst::messaging::attachment::UnicodeAttachment
);
flavor!(
    ansi,
    outlook_pst::AnsiPstFile,
    outlook_pst::messaging::store::AnsiStore,
    outlook_pst::messaging::message::AnsiMessage,
    outlook_pst::messaging::attachment::AnsiAttachment
);
