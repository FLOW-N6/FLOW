//! Outlook mail stores and single messages (ADR 0085): PST and OST (MS-PST), MSG (MS-OXMSG).
//!
//! Both formats carry MAPI properties; this crate reads them into one plain model
//! ([`Item`], [`Attachment`], [`Recipient`]) so that the engine (one row per message) and the
//! image layer (attachments as files under `[mail]/…`) see the same thing. Nothing here writes:
//! the PST reader is opened from a reader without a write handle, the MSG reader is a
//! Compound File opened read-only.
//!
//! Paths: every item has a `dir`, the folder path in the store plus a label of its own
//! (`Inbox/Report Q3 [200024]`); its attachments are files below it, an embedded message is a
//! directory below it. The engine names attachments by these paths, the image layer serves them.

pub mod diag;
pub mod mapi;
pub mod msg;
pub mod pst;
pub mod rtf;

use std::collections::BTreeMap;
use std::io::{Read, Seek};

pub use mapi::{Prop, Props};

/// The formats this crate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// PST or OST (`!BDN`), Unicode or ANSI, also the 4 KiB OST layout of Outlook 2013+.
    Pst,
    /// A single message saved by Outlook (`.msg`, a Compound File).
    Msg,
}

/// Magic of a PST/OST file (`dwMagic`).
pub const PST_MAGIC: &[u8; 4] = b"!BDN";
/// Magic of a Compound File (MSG, but also old Office documents).
pub const CFB_MAGIC: &[u8; 8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";

/// Format by the first bytes. A Compound File is only a candidate for MSG; [`msg::is_msg`]
/// decides (old Word/Excel files share the magic).
pub fn sniff(head: &[u8]) -> Option<Format> {
    if head.starts_with(PST_MAGIC) {
        Some(Format::Pst)
    } else if head.starts_with(CFB_MAGIC) {
        Some(Format::Msg)
    } else {
        None
    }
}

/// Format of a whole file: PST by magic, MSG by magic and the MSG property stream.
pub fn detect<R: Read + Seek + ?Sized>(r: &mut R) -> Option<Format> {
    let mut head = [0u8; 8];
    r.seek(std::io::SeekFrom::Start(0)).ok()?;
    r.read_exact(&mut head).ok()?;
    r.seek(std::io::SeekFrom::Start(0)).ok()?;
    match sniff(&head)? {
        Format::Pst => Some(Format::Pst),
        Format::Msg => {
            let is = msg::is_msg(&mut *r);
            r.seek(std::io::SeekFrom::Start(0)).ok()?;
            is.then_some(Format::Msg)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MailError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Format(String),
    #[error("not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, MailError>;

/// A recipient (row of the recipient table).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Recipient {
    /// `PidTagRecipientType`: 1 to, 2 cc, 3 bcc (0x10000000 bit: resent).
    pub kind: Option<i32>,
    pub name: Option<String>,
    /// `PidTagEmailAddress` (may be an Exchange DN).
    pub address: Option<String>,
    /// `PidTagSmtpAddress` if present.
    pub smtp: Option<String>,
}

impl Recipient {
    /// The best address: SMTP, else the address if it looks like one.
    pub fn best_address(&self) -> Option<&str> {
        self.smtp
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(self.address.as_deref().filter(|s| s.contains('@')))
    }

    /// `Name <address>`, the name, or the address.
    pub fn display(&self) -> Option<String> {
        let name = self.name.as_deref().filter(|s| !s.is_empty());
        match (name, self.best_address().or(self.address.as_deref())) {
            (Some(n), Some(a)) if n != a => Some(format!("{n} <{a}>")),
            (Some(n), _) => Some(n.to_string()),
            (None, Some(a)) => Some(a.to_string()),
            (None, None) => None,
        }
    }
}

/// Where the content of an attachment lives, for [`attachment_data`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Locator {
    /// PST: node of the message and node of the attachment (sub-node of the message).
    Pst { message: u32, attachment: u32 },
    /// MSG: path of the attachment storage, e.g. `/__attach_version1.0_#00000000`.
    Msg { storage: String },
}

/// An attachment of an item.
#[derive(Debug, Clone)]
pub struct Attachment {
    /// Position in the attachment table.
    pub index: usize,
    /// File name, unique within the item and safe as a path component.
    pub file_name: String,
    /// Path below the store: `<item dir>/<file name>`.
    pub path: String,
    /// Properties without the content (`PidTagAttachDataBinary`/`Object`).
    pub props: Props,
    /// Length of the content in bytes; `None` if the content is not readable (reference, OLE
    /// storage that is not a stream, embedded message inside a PST embedded message).
    pub size: Option<u64>,
    /// Where the content is; `None` if not readable.
    pub locator: Option<Locator>,
    /// The attachment is a message (`afEmbeddedMessage`); its rows come as an item of its own.
    pub embedded: bool,
}

impl Attachment {
    pub fn method(&self) -> Option<i64> {
        self.props.int(mapi::ATTACH_METHOD)
    }
}

/// A message or other item (contact, appointment …) of a store, or a message from a `.msg`.
#[derive(Debug, Clone)]
pub struct Item {
    /// Folder path in the store (display names joined with `/`); empty for MSG.
    pub folder: String,
    /// Stable identifier in the file: `nid:0x00200024` (PST), `msg` (MSG), `<parent>/att:<n>`
    /// for an embedded message.
    pub id: String,
    /// Directory of the item below the store, parent of its attachments.
    pub dir: String,
    /// Identifier of the message this one is attached to.
    pub embedded_in: Option<String>,
    pub props: Props,
    pub recipients: Vec<Recipient>,
    pub attachments: Vec<Attachment>,
}

/// Counters of a walk over a store.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub folders: usize,
    pub items: usize,
    /// Items, folders or attachments that could not be read, with the reason (at most 50).
    pub errors: Vec<String>,
    pub error_count: usize,
    /// Items delivered with parts missing (an unreadable attachment, attachment or recipient
    /// table, or property), with the reason (at most 50).
    pub partial: Vec<String>,
    pub partial_count: usize,
    /// Messages attached to an attached message inside a PST: listed as attachments, but not
    /// items of their own (the reader opens attachments of top-level messages only).
    pub unread_nested: usize,
}

impl Summary {
    pub(crate) fn error(&mut self, e: impl std::fmt::Display) {
        self.error_count += 1;
        if self.errors.len() < 50 {
            self.errors.push(e.to_string());
        }
    }

    pub(crate) fn partial(&mut self, e: impl std::fmt::Display) {
        self.partial_count += 1;
        if self.partial.len() < 50 {
            self.partial.push(e.to_string());
        }
    }
}

/// Hands an item to the caller. A crash there (converting this item) costs this item, not the
/// rest of the store: it is counted in `sum` and the walk goes on.
pub(crate) fn deliver(
    on_item: &mut dyn FnMut(Item) -> bool,
    item: Item,
    sum: &mut Summary,
) -> bool {
    let id = item.id.clone();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_item(item))) {
        Ok(go_on) => {
            sum.items += 1;
            go_on
        }
        Err(_) => {
            // Without the text of the panic: it may quote the message.
            sum.error(format!("{id}: internal error while reading the item"));
            true
        }
    }
}

/// A reader without lifetime bound, as the PST reader needs it.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Walks all items of a store or message. `on_item` returns `false` to stop.
pub fn walk(
    reader: Box<dyn ReadSeek>,
    format: Format,
    on_item: &mut dyn FnMut(Item) -> bool,
) -> Result<Summary> {
    walk_filtered(reader, format, None, on_item)
}

/// Like [`walk`]; `filter` (message class → read?) skips items of a store before they are
/// opened, by the class in the folder's contents table. Only a speed-up: callers still check
/// what they get (an item without a class in the table is always read; MSG is not filtered).
pub fn walk_filtered(
    reader: Box<dyn ReadSeek>,
    format: Format,
    filter: Option<&dyn Fn(&str) -> bool>,
    on_item: &mut dyn FnMut(Item) -> bool,
) -> Result<Summary> {
    match format {
        Format::Pst => pst::walk(reader, filter, None, on_item),
        Format::Msg => msg::walk(reader, on_item),
    }
}

/// Only the message with the identifier `nid:0x…` (and the messages embedded in it) of a store:
/// the walk ends after it and opens no other message. MSG files hold one message anyway.
/// Used to read back the source row of a single record.
pub fn walk_message_borrowed<R: Read + Seek + ?Sized>(
    r: &mut R,
    format: Format,
    nid: u32,
    on_item: &mut dyn FnMut(Item) -> bool,
) -> Result<Summary> {
    // SAFETY: as in `walk_borrowed`.
    let reader = unsafe { erase(r) };
    match format {
        Format::Pst => pst::walk(reader, None, Some(nid), on_item),
        Format::Msg => msg::walk(reader, on_item),
    }
}

/// The NID of a store item from its identifier (`nid:0x00200024`, also of an embedded message
/// `nid:0x00200024/att:1`); `None` for MSG items and anything else.
pub fn item_nid(id: &str) -> Option<u32> {
    let hex = id.strip_prefix("nid:0x")?;
    let hex = hex.split('/').next()?;
    u32::from_str_radix(hex, 16).ok()
}

/// The content of an attachment.
pub fn attachment_data(reader: Box<dyn ReadSeek>, locator: &Locator) -> Result<Vec<u8>> {
    match locator {
        Locator::Pst {
            message,
            attachment,
        } => pst::attachment_data(reader, *message, *attachment),
        Locator::Msg { storage } => msg::attachment_data(reader, storage),
    }
}

/// [`walk`] over a borrowed reader (a file inside an image).
pub fn walk_borrowed<R: Read + Seek + ?Sized>(
    r: &mut R,
    format: Format,
    filter: Option<&dyn Fn(&str) -> bool>,
    on_item: &mut dyn FnMut(Item) -> bool,
) -> Result<Summary> {
    // SAFETY: see `erase`; `walk` drops the reader before it returns and hands out owned
    // items only.
    walk_filtered(unsafe { erase(r) }, format, filter, on_item)
}

/// [`attachment_data`] over a borrowed reader.
pub fn attachment_data_borrowed<R: Read + Seek + ?Sized>(
    r: &mut R,
    locator: &Locator,
) -> Result<Vec<u8>> {
    // SAFETY: as in `walk_borrowed`.
    attachment_data(unsafe { erase(r) }, locator)
}

/// A boxed reader over a borrow, with the lifetime erased: the PST reader wants an owned
/// `'static` reader, a file inside an image is only borrowed.
///
/// # Safety
/// The box must be dropped before the borrow ends. `walk` and `attachment_data` guarantee
/// it: everything that holds the reader (store, folders, messages, all `Rc`) is created and
/// dropped inside them, the crate keeps no globals and starts no threads, and the results
/// are owned values.
unsafe fn erase<R: Read + Seek + ?Sized>(r: &mut R) -> Box<dyn ReadSeek> {
    struct Borrowed<'a, R: ?Sized>(&'a mut R);
    impl<R: Read + ?Sized> Read for Borrowed<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl<R: Seek + ?Sized> Seek for Borrowed<'_, R> {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }
    let b: Box<dyn ReadSeek + '_> = Box::new(Borrowed(r));
    // SAFETY: only the lifetime changes (same vtable and layout); the caller keeps the box
    // inside the borrow.
    unsafe { std::mem::transmute::<Box<dyn ReadSeek + '_>, Box<dyn ReadSeek + 'static>>(b) }
}

/// A file name that is safe as one path component: no separators, no control characters,
/// no reserved Windows characters, at most 120 characters, not empty.
pub fn safe_name(name: &str, fallback: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    s = s.trim().trim_matches('.').trim().to_string();
    if s.chars().count() > 120 {
        // Keep the extension.
        let ext = s
            .rsplit_once('.')
            .map(|(_, e)| e)
            .filter(|e| e.len() <= 10 && !e.is_empty())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let keep = 120usize.saturating_sub(ext.chars().count());
        s = s.chars().take(keep).collect::<String>().trim().to_string() + &ext;
    }
    if s.is_empty() || s == "." || s == ".." {
        fallback.to_string()
    } else {
        s
    }
}

/// Makes `name` unique among `taken` by appending ` (2)`, ` (3)` … before the extension.
pub(crate) fn unique_name(name: String, taken: &mut BTreeMap<String, ()>) -> String {
    let key = |s: &str| s.to_lowercase();
    if taken.insert(key(&name), ()).is_none() {
        return name;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    for n in 2.. {
        let cand = format!("{stem} ({n}){ext}");
        if taken.insert(key(&cand), ()).is_none() {
            return cand;
        }
    }
    unreachable!()
}

/// Directory name of an item: subject (shortened) and identifier, e.g. `Report Q3 [200024]`.
pub fn item_dir_name(subject: Option<&str>, short_id: &str) -> String {
    let subject: String = subject.unwrap_or("").chars().take(60).collect::<String>();
    let subject = safe_name(&subject, "");
    if subject.is_empty() {
        format!("[{short_id}]")
    } else {
        format!("{subject} [{short_id}]")
    }
}

/// Builds the attachment list of an item: unique file names, paths below `dir`.
pub(crate) fn name_attachments(dir: &str, atts: &mut [Attachment]) {
    let mut taken = BTreeMap::new();
    for a in atts.iter_mut() {
        let raw = a
            .props
            .text(mapi::ATTACH_LONG_FILENAME)
            .or_else(|| a.props.text(mapi::ATTACH_FILENAME))
            .or_else(|| a.props.text(mapi::DISPLAY_NAME))
            .unwrap_or_default();
        let fallback = format!("attachment-{}", a.index + 1);
        let mut name = safe_name(&raw, &fallback);
        if a.embedded && !name.to_lowercase().ends_with(".msg") {
            // The embedded message is a directory, not a file; mark it as a message.
            name = format!("{name}.msg");
        }
        let name = unique_name(name, &mut taken);
        a.path = join(dir, &name);
        a.file_name = name;
    }
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        assert_eq!(safe_name("a/b\\c:d.txt", "x"), "a_b_c_d.txt");
        assert_eq!(safe_name("  ..  ", "x"), "x");
        assert_eq!(safe_name("", "x"), "x");
        assert_eq!(safe_name("ok\u{0}.pdf", "x"), "ok_.pdf");
        let long = format!("{}.docx", "a".repeat(300));
        let s = safe_name(&long, "x");
        assert!(s.ends_with(".docx") && s.chars().count() == 120, "{s}");
    }

    #[test]
    fn unique() {
        let mut t = BTreeMap::new();
        assert_eq!(unique_name("a.pdf".into(), &mut t), "a.pdf");
        assert_eq!(unique_name("A.pdf".into(), &mut t), "A (2).pdf");
        assert_eq!(unique_name("a.pdf".into(), &mut t), "a (3).pdf");
        assert_eq!(unique_name("noext".into(), &mut t), "noext");
        assert_eq!(unique_name("noext".into(), &mut t), "noext (2)");
    }

    #[test]
    fn dir_names() {
        assert_eq!(item_dir_name(Some("Re: a/b"), "200024"), "Re_ a_b [200024]");
        assert_eq!(item_dir_name(None, "msg"), "[msg]");
    }

    #[test]
    fn recipients() {
        let r = Recipient {
            kind: Some(1),
            name: Some("Ann".into()),
            address: Some("/o=ex/cn=ann".into()),
            smtp: Some("ann@example.invalid".into()),
        };
        assert_eq!(r.display().as_deref(), Some("Ann <ann@example.invalid>"));
        let r = Recipient {
            name: None,
            address: Some("bob@example.invalid".into()),
            ..Default::default()
        };
        assert_eq!(r.display().as_deref(), Some("bob@example.invalid"));
    }
}
