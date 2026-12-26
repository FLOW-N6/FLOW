//! From object spaces to the plain model: pages of a section, sections of a table of contents,
//! embedded files (MS-ONE 2.7: the structure of sections and pages).

use crate::bytes::{ExGuid, Guid, Rd, ansi, filetime, slice, time32, utf16};
use crate::props::{PropSet, Val, pid};
use crate::space::{Body, Revision, Space};
use crate::store::{GUID_FILE_DATA_FOOTER, GUID_FILE_DATA_HEADER, Header, Store, id};
use crate::{Error, Kind};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};

/// JCIDs (MS-ONE 2.1.13) this module looks at.
mod jcid {
    pub const TITLE_NODE: u32 = 0x0006_002C;
    pub const IMAGE_NODE: u32 = 0x0006_0011;
    pub const EMBEDDED_FILE_NODE: u32 = 0x0006_0035;
}

/// A OneNote file read into the plain model.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    pub kind: Kind,
    /// `guidFile`: identity of this file; a table of contents names its sections by it.
    pub file_guid: String,
    /// `guidAncestor`: for a section the `guidFile` of the table of contents it belonged to.
    pub ancestor_guid: Option<String>,
    /// `guidFileVersion` and `nFileVersionGeneration`: change with every write.
    pub file_version: String,
    pub generation: u64,
    /// Version of the code that wrote the file last, the oldest and the newest that wrote it
    /// (0x2A: OneNote 2010 and later for sections, 0x1B for tables of contents).
    pub writers: [u32; 3],
    /// Length according to the header (`cbExpectedFileLength`) and length of the data read.
    pub expected_len: u64,
    pub len: u64,
    /// Password-protected section: the content is encrypted and not read.
    pub encrypted: bool,
    pub pages: Vec<Page>,
    /// Table of contents: the sections of the notebook.
    pub sections: Vec<TocEntry>,
    /// Embedded files and pictures; [`Page::files`] points here.
    pub files: Vec<EmbeddedFile>,
    /// Page titles that only earlier revisions of the section still hold (renamed or deleted pages).
    pub earlier_titles: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    /// Position in the section (1-based); pages no longer in the section's page list follow.
    pub number: usize,
    /// Identity of the page (its object space).
    pub id: String,
    pub title: Option<String>,
    /// Subpage level (1: page, 2 and 3: subpages).
    pub level: Option<u64>,
    /// Unix seconds. The page's own creation time; without one the earliest paragraph change, then
    /// `created_source` names it.
    pub created: Option<i64>,
    /// `None`: `created` is the value stored for the page (or missing).
    pub created_source: Option<&'static str>,
    /// Unix seconds. The page's own change time; without one, or if a paragraph changed later, the
    /// latest paragraph change, then `modified_source` names it.
    pub modified: Option<i64>,
    /// `None`: `modified` is the value stored for the page (or missing).
    pub modified_source: Option<&'static str>,
    /// The change time stored for the page, if `modified` is a later paragraph change.
    pub modified_stored: Option<i64>,
    pub authors: Vec<String>,
    /// In the current page list of the section; `false`: the page's data is still in the file,
    /// but the section no longer lists it (deleted or moved, not yet cleaned up).
    pub linked: bool,
    /// Text of the page body in page order (title area excluded).
    pub paragraphs: Vec<Paragraph>,
    /// Text in the title area (title, date and time as shown on the page).
    pub title_lines: Vec<String>,
    pub links: Vec<String>,
    /// Indexes into [`Document::files`].
    pub files: Vec<usize>,
    /// Text that only earlier revisions or page versions of this page hold.
    pub history: Vec<Paragraph>,
    pub revisions: usize,
}

/// [`Page::created_source`]: no creation time stored, the page is at least this old.
pub const SOURCE_EARLIEST_PARAGRAPH: &str = "earliest paragraph change";
/// [`Page::modified_source`]: no or an earlier change time stored for the page.
pub const SOURCE_LATEST_PARAGRAPH: &str = "latest paragraph change";

impl Page {
    /// Title, otherwise the first line of the title area or of the text.
    pub fn display_title(&self) -> Option<&str> {
        self.title
            .as_deref()
            .or_else(|| self.title_lines.first().map(String::as_str))
            .or_else(|| self.paragraphs.first().map(|p| p.text.as_str()))
    }

    /// The page text, one paragraph per line.
    pub fn text(&self) -> String {
        let v: Vec<&str> = self.paragraphs.iter().map(|p| p.text.as_str()).collect();
        v.join("\n")
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Paragraph {
    pub text: String,
    /// Last change of the paragraph, Unix seconds.
    pub modified: Option<i64>,
    pub author: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TocEntry {
    /// File name of the section (or section group folder).
    pub name: String,
    /// `guidFile` of the section.
    pub file_guid: Option<String>,
    pub order: Option<u64>,
    /// `false`: only in an earlier revision of the table of contents (removed or renamed).
    pub current: bool,
}

/// Where the content of an embedded file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Storage {
    /// In this file, at [`EmbeddedFile::offset`].
    Inline,
    /// In a file next to the section (`<file>`, OneNote's `onefiles` folder).
    External,
    /// Referenced, but not stored (`<invfdo>` or a store entry that is not there).
    Missing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedFile {
    /// File name as attached or the picture's file name; `None` if the page does not name it.
    pub name: Option<String>,
    /// Extension stored with the reference (e.g. `.png`).
    pub extension: Option<String>,
    /// GUID of the file data store object, or the external file name.
    pub reference: String,
    pub storage: Storage,
    pub offset: Option<u64>,
    pub size: Option<u64>,
    /// Number of the page it is on ([`Page::number`]); `None`: no page references it any more.
    pub page: Option<usize>,
    pub picture: bool,
}

impl EmbeddedFile {
    /// A file name for listing it as a file: the stored name, otherwise the reference with the
    /// extension.
    pub fn file_name(&self) -> String {
        if let Some(n) = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            return n.to_string();
        }
        let stem = self
            .reference
            .trim_matches(|c| c == '{' || c == '}')
            .to_ascii_lowercase();
        match self.extension.as_deref() {
            Some(e) if !e.is_empty() => format!("{stem}.{}", e.trim_start_matches('.')),
            _ => format!("{stem}.bin"),
        }
    }
}

impl Document {
    /// Relative path of every embedded file stored in this file, aligned with [`Document::files`]
    /// (`None`: content not in this file): `<page number> <title>/<file name>`, files no page
    /// references under `unreferenced/`. Unique within the document; the image layer lists the
    /// files under these paths and the records link them by the same ones.
    pub fn file_paths(&self) -> Vec<Option<String>> {
        let mut used = HashSet::new();
        self.files
            .iter()
            .map(|f| {
                if f.storage != Storage::Inline {
                    return None;
                }
                let dir = match f
                    .page
                    .and_then(|n| self.pages.iter().find(|p| p.number == n))
                {
                    Some(p) => match p.display_title().map(clean) {
                        Some(t) if !t.is_empty() => format!("{:03} {t}", p.number),
                        _ => format!("{:03}", p.number),
                    },
                    None => "unreferenced".to_string(),
                };
                let name = match clean(&f.file_name()) {
                    n if n.is_empty() || n == "." || n == ".." => "file".to_string(),
                    n => n,
                };
                let mut path = format!("{dir}/{name}");
                let mut k = 2;
                while !used.insert(path.to_lowercase()) {
                    let (stem, ext) = match name.rsplit_once('.') {
                        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
                        _ => (name.as_str(), String::new()),
                    };
                    path = format!("{dir}/{stem} ({k}){ext}");
                    k += 1;
                }
                Some(path)
            })
            .collect()
    }
}

/// A path segment from free text: no separators or control characters, at most 100 characters.
fn clean(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(100)
        .collect();
    t.trim().trim_matches('.').trim().to_string()
}

/// Reads a OneNote file. Errors only if it is not one or its root cannot be read; damage further
/// down costs what it holds and is listed in [`Document::warnings`].
pub fn parse(data: &[u8]) -> Result<Document, Error> {
    let h = Header::parse(data)?;
    let mut store = Store::new(data, &h);
    let root = store.list(h.root);
    if root.is_empty() {
        return Err(Error::Format("root file node list not readable".into()));
    }
    let mut root_space = None;
    let mut space_refs = Vec::new();
    let mut file_lists = Vec::new();
    for n in &root {
        match n.id {
            id::OBJECT_SPACE_MANIFEST_ROOT => root_space = n.rd().exguid(),
            id::OBJECT_SPACE_MANIFEST_LIST_REF => {
                if let (Some(g), Some(f)) = (n.rd().exguid(), n.fcr) {
                    space_refs.push((g, f));
                }
            }
            id::FILE_DATA_STORE_LIST_REF => file_lists.extend(n.fcr),
            _ => {}
        }
    }
    let mut stored: HashMap<Guid, (u64, u64)> = HashMap::new();
    let mut stored_order = Vec::new();
    for fcr in file_lists {
        for n in store.list(fcr) {
            if n.id != id::FILE_DATA_STORE_OBJECT_REF {
                continue;
            }
            let (Some(fcr), Some(g)) = (n.fcr, n.rd().guid()) else {
                continue;
            };
            match file_data(data, fcr) {
                Some(loc) => {
                    if stored.insert(g, loc).is_none() {
                        stored_order.push(g);
                    }
                }
                None => store_warn(&mut store, format!("embedded file {g} not readable")),
            }
        }
    }
    let spaces: Vec<Space<'_>> = space_refs
        .iter()
        .map(|&(g, f)| Space::read(&mut store, g, f))
        .collect();
    let mut doc = Document {
        kind: h.kind,
        file_guid: h.file.to_string(),
        ancestor_guid: (!h.ancestor.is_nil()).then(|| h.ancestor.to_string()),
        file_version: h.file_version.to_string(),
        generation: h.generation,
        writers: h.ffv,
        expected_len: h.expected_len,
        len: data.len() as u64,
        encrypted: spaces.iter().any(|s| s.encrypted),
        pages: Vec::new(),
        sections: Vec::new(),
        files: Vec::new(),
        earlier_titles: Vec::new(),
        warnings: Vec::new(),
    };
    if h.expected_len > data.len() as u64 {
        doc.warnings.push(format!(
            "file shorter than its header says ({} of {} bytes)",
            data.len(),
            h.expected_len
        ));
    }
    if doc.encrypted {
        doc.warnings
            .push("password-protected section: the content is encrypted and not read".into());
    }
    let root_space = root_space.or_else(|| space_refs.first().map(|s| s.0));
    let mut files = Files {
        stored: &stored,
        by_ref: HashMap::new(),
        list: Vec::new(),
    };
    match h.kind {
        Kind::Section => section(&mut doc, &spaces, root_space, &mut files),
        Kind::Toc => toc(&mut doc, &spaces, root_space),
    }
    // Stored files no page references (any more).
    for g in stored_order {
        let key = g.to_string();
        if !files.by_ref.contains_key(&key)
            && let Some(&(off, len)) = stored.get(&g)
        {
            files.by_ref.insert(key.clone(), files.list.len());
            files.list.push(EmbeddedFile {
                name: None,
                extension: None,
                reference: key,
                storage: Storage::Inline,
                offset: Some(off),
                size: Some(len),
                page: None,
                picture: false,
            });
        }
    }
    doc.files = files.list;
    doc.warnings.append(&mut store.warnings);
    Ok(doc)
}

fn store_warn(s: &mut Store<'_>, w: String) {
    if s.warnings.len() < 50 {
        s.warnings.push(w);
    }
}

/// FileDataStoreObject (MS-ONESTORE 2.6.13): header GUID, length, 12 reserved bytes, the data,
/// padding to 8 bytes and the footer GUID. `(offset, length)` of the data.
fn file_data(data: &[u8], (stp, cb): (u64, u64)) -> Option<(u64, u64)> {
    let head = slice(data, stp, 36)?;
    let mut r = Rd::new(head);
    if r.guid()? != GUID_FILE_DATA_HEADER {
        return None;
    }
    let len = r.u64()?;
    let start = stp.checked_add(36)?;
    let end = start.checked_add(len)?;
    if end > stp.checked_add(cb)? || end > data.len() as u64 {
        return None;
    }
    let footer_at = start.checked_add(len.div_ceil(8) * 8)?;
    match slice(data, footer_at, 16).map(|f| Rd::new(f).guid()) {
        Some(Some(g)) if g == GUID_FILE_DATA_FOOTER => Some((start, len)),
        _ => None,
    }
}

struct Files<'s> {
    stored: &'s HashMap<Guid, (u64, u64)>,
    by_ref: HashMap<String, usize>,
    list: Vec<EmbeddedFile>,
}

impl Files<'_> {
    /// The file a FileData object references; added on first sight.
    fn get(
        &mut self,
        reference: &str,
        extension: &str,
        name: Option<&str>,
        picture: bool,
        page: usize,
    ) -> usize {
        let (storage, key, loc) = if let Some(g) = reference.strip_prefix("<ifndf>") {
            let key = g.trim().to_ascii_uppercase();
            let loc = self
                .stored
                .iter()
                .find(|(k, _)| k.to_string() == key)
                .map(|(_, v)| *v);
            let storage = if loc.is_some() {
                Storage::Inline
            } else {
                Storage::Missing
            };
            (storage, key, loc)
        } else if let Some(f) = reference.strip_prefix("<file>") {
            (Storage::External, f.to_string(), None)
        } else {
            (Storage::Missing, reference.to_string(), None)
        };
        if let Some(&i) = self.by_ref.get(&key) {
            let f = &mut self.list[i];
            if f.name.is_none() {
                f.name = name.map(str::to_string);
            }
            return i;
        }
        let i = self.list.len();
        self.by_ref.insert(key.clone(), i);
        self.list.push(EmbeddedFile {
            name: name.map(str::to_string),
            extension: (!extension.is_empty()).then(|| extension.to_string()),
            reference: key,
            storage,
            offset: loc.map(|l| l.0),
            size: loc.map(|l| l.1),
            page: Some(page),
            picture,
        });
        i
    }
}

/// Text of an object: Unicode or single-byte.
fn text_of(p: &PropSet<'_>) -> Option<String> {
    let t = if let Some(b) = p.bytes(pid::RICH_EDIT_TEXT_UNICODE) {
        utf16(b)
    } else {
        ansi(p.bytes(pid::TEXT_EXTENDED_ASCII)?)
    };
    let t = t.trim_end_matches(['\0', '\r', '\n']).to_string();
    (!t.trim().is_empty()).then_some(t)
}

fn string(p: &PropSet<'_>, id: u32) -> Option<String> {
    p.bytes(id)
        .map(utf16)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn guid_prop(p: &PropSet<'_>, id: u32) -> Option<String> {
    p.bytes(id)
        .filter(|b| b.len() == 16)
        .and_then(|b| Rd::new(b).guid())
        .map(|g| g.to_string())
}

/// Depth-first walk of an object graph along all object references, in stored order.
struct Walk<'w, 'a> {
    sp: &'w Space<'a>,
    chain: Vec<&'w Revision>,
    seen: HashSet<ExGuid>,
    body: Vec<Paragraph>,
    title: Vec<String>,
    links: Vec<String>,
    authors: BTreeSet<String>,
    files: Vec<usize>,
    spaces: Vec<ExGuid>,
    toc: Vec<TocEntry>,
    /// Referenced objects whose data is damaged.
    unreadable: usize,
}

#[derive(Clone, Default)]
struct Ctx {
    in_title: bool,
    author: Option<String>,
    name: Option<String>,
    picture: bool,
}

const MAX_WALK_DEPTH: usize = 256;
const MAX_WALK_OBJECTS: usize = 1_000_000;

impl<'w, 'a> Walk<'w, 'a> {
    fn new(sp: &'w Space<'a>, rev: &'w Revision) -> Walk<'w, 'a> {
        Walk {
            sp,
            chain: sp.chain(rev),
            seen: HashSet::new(),
            body: Vec::new(),
            title: Vec::new(),
            links: Vec::new(),
            authors: BTreeSet::new(),
            files: Vec::new(),
            spaces: Vec::new(),
            toc: Vec::new(),
            unreadable: 0,
        }
    }

    fn author(&self, p: &PropSet<'_>) -> Option<String> {
        [pid::AUTHOR_MOST_RECENT, pid::AUTHOR_ORIGINAL]
            .iter()
            .find_map(|&id| match p.get(id)? {
                Val::Objects(v) => {
                    v.iter()
                        .flatten()
                        .find_map(|o| match &self.sp.lookup(&self.chain, o)?.body {
                            Body::Props(a) => string(a, pid::AUTHOR),
                            _ => None,
                        })
                }
                _ => None,
            })
    }

    fn visit(&mut self, oid: ExGuid, ctx: &Ctx, depth: usize, files: &mut Files<'_>, page: usize) {
        if depth > MAX_WALK_DEPTH || self.seen.len() > MAX_WALK_OBJECTS || !self.seen.insert(oid) {
            return;
        }
        let Some(obj) = self.sp.lookup(&self.chain, &oid) else {
            return;
        };
        let p = match &obj.body {
            Body::Props(p) => p,
            Body::FileData {
                reference,
                extension,
            } => {
                let i = files.get(reference, extension, ctx.name.as_deref(), ctx.picture, page);
                if !self.files.contains(&i) {
                    self.files.push(i);
                }
                return;
            }
            Body::Unreadable => {
                self.unreadable += 1;
                return;
            }
        };
        let jcid = obj.jcid.or_else(|| self.sp.jcid(&oid));
        let mut ctx = ctx.clone();
        if jcid == Some(jcid::TITLE_NODE) {
            ctx.in_title = true;
        }
        if jcid == Some(jcid::IMAGE_NODE) {
            ctx.picture = true;
        }
        if jcid == Some(jcid::EMBEDDED_FILE_NODE) {
            ctx.picture = false;
        }
        if let Some(a) = self.author(p) {
            self.authors.insert(a.clone());
            ctx.author = Some(a);
        }
        if let Some(a) = string(p, pid::AUTHOR) {
            self.authors.insert(a);
        }
        if let Some(n) = string(p, pid::EMBEDDED_FILE_NAME)
            .or_else(|| string(p, pid::IMAGE_FILENAME))
            .or_else(|| string(p, pid::IMAGE_ALT_TEXT).filter(|_| ctx.name.is_none()))
        {
            ctx.name = Some(n);
        }
        if let Some(t) = text_of(p) {
            if ctx.in_title {
                self.title.push(t);
            } else {
                self.body.push(Paragraph {
                    text: t,
                    modified: p
                        .int(pid::LAST_MODIFIED_TIME)
                        .and_then(|v| time32(v as u32)),
                    author: ctx.author.clone(),
                });
            }
        }
        if let Some(u) = string(p, pid::WZ_HYPERLINK_URL)
            && !self.links.contains(&u)
        {
            self.links.push(u);
        }
        if let Some(name) = string(p, pid::FOLDER_CHILD_FILENAME) {
            self.toc.push(TocEntry {
                name,
                file_guid: guid_prop(p, pid::FILE_IDENTITY_GUID),
                order: p.int(pid::NOTEBOOK_ELEMENT_ORDERING_ID),
                current: true,
            });
        }
        for (k, v) in &p.props {
            match v {
                Val::Objects(objs)
                    if *k != pid::AUTHOR_MOST_RECENT && *k != pid::AUTHOR_ORIGINAL =>
                {
                    for o in objs.iter().flatten() {
                        self.visit(*o, &ctx, depth + 1, files, page);
                    }
                }
                Val::Spaces(s) if *k == pid::CHILD_GRAPH_SPACE_ELEMENT_NODES => {
                    self.spaces.extend(s.iter().flatten());
                }
                _ => {}
            }
        }
    }
}

/// All texts an object space holds in any revision or context, with their change time.
fn all_texts(sp: &Space<'_>) -> Vec<Paragraph> {
    let mut v = Vec::new();
    for o in &sp.objects {
        if let Body::Props(p) = &o.body
            && let Some(t) = text_of(p)
        {
            v.push(Paragraph {
                text: t,
                modified: p
                    .int(pid::LAST_MODIFIED_TIME)
                    .and_then(|x| time32(x as u32)),
                author: None,
            });
        }
    }
    v
}

fn section(doc: &mut Document, spaces: &[Space<'_>], root: Option<ExGuid>, files: &mut Files<'_>) {
    let section_space = spaces.iter().find(|s| Some(s.gosid) == root);
    // Page order from the section's page series.
    let mut order: Vec<ExGuid> = Vec::new();
    let mut damage = Damage::default();
    let mut current_titles = BTreeSet::new();
    if let Some(sp) = section_space
        && let Some(rev) = sp.current(1)
    {
        let mut w = Walk::new(sp, rev);
        let mut scratch = Files {
            stored: files.stored,
            by_ref: HashMap::new(),
            list: Vec::new(),
        };
        if let Some(r) = sp.root(&w.chain.clone(), 1) {
            w.visit(r, &Ctx::default(), 0, &mut scratch, 0);
        }
        damage.objects += w.unreadable;
        for s in w.spaces {
            if !order.contains(&s) {
                order.push(s);
            }
        }
    }
    let mut rest: Vec<&Space<'_>> = spaces
        .iter()
        .filter(|s| Some(s.gosid) != root && !order.contains(&s.gosid))
        .collect();
    let mut ordered: Vec<(&Space<'_>, bool)> = order
        .iter()
        .filter_map(|g| spaces.iter().find(|s| s.gosid == *g))
        .map(|s| (s, true))
        .collect();
    ordered.extend(rest.drain(..).map(|s| (s, false)));
    for (i, (sp, linked)) in ordered.into_iter().enumerate() {
        let number = i + 1;
        let Some(page) = page(sp, linked, number, files, &mut damage) else {
            continue;
        };
        if let Some(t) = &page.title {
            current_titles.insert(t.clone());
        }
        doc.pages.push(page);
    }
    // In an encrypted section nothing is readable; that has a warning of its own.
    if !doc.encrypted {
        damage.report(&mut doc.warnings);
    }
    // Titles in earlier revisions of the section (its page metadata).
    if let Some(sp) = section_space {
        let mut seen = BTreeSet::new();
        for o in &sp.objects {
            if let Body::Props(p) = &o.body
                && let Some(t) = string(p, pid::CACHED_TITLE_STRING)
                && !current_titles.contains(&t)
                && seen.insert(t.clone())
            {
                doc.earlier_titles.push(t);
            }
        }
    }
}

/// What damage in the object spaces cost, for one warning each.
#[derive(Default)]
struct Damage {
    /// Objects of the current content that are not readable.
    objects: usize,
    /// Pages without a current revision.
    pages: usize,
}

impl Damage {
    fn report(&self, warnings: &mut Vec<String>) {
        if self.objects > 0 {
            warnings.push(format!(
                "{} object(s) not readable: text or files of their pages may be missing",
                self.objects
            ));
        }
        if self.pages > 0 {
            warnings.push(format!(
                "{} page(s) without a readable current revision: only text found in the rest of \
                 their data is listed, as earlier text",
                self.pages
            ));
        }
    }
}

fn page(
    sp: &Space<'_>,
    linked: bool,
    number: usize,
    files: &mut Files<'_>,
    damage: &mut Damage,
) -> Option<Page> {
    let Some(rev) = sp.current(1) else {
        return page_without_revision(sp, linked, number, damage);
    };
    let mut w = Walk::new(sp, rev);
    let chain = w.chain.clone();
    let mut title = None;
    let mut level = None;
    let mut created = None;
    // Metadata root (role 2): title, level, creation.
    if let Some(m) = sp.root(&chain, 2)
        && let Some(o) = sp.lookup(&chain, &m)
        && let Body::Props(p) = &o.body
    {
        title = string(p, pid::CACHED_TITLE_STRING)
            .or_else(|| string(p, pid::CACHED_TITLE_STRING_FROM_PAGE));
        level = p.int(pid::PAGE_LEVEL);
        created = p
            .int(pid::TOPOLOGY_CREATION_TIMESTAMP)
            .and_then(filetime)
            .or_else(|| {
                p.int(pid::CREATION_TIMESTAMP)
                    .and_then(|v| time32(v as u32))
            });
    }
    if let Some(r) = sp.root(&chain, 1) {
        w.visit(r, &Ctx::default(), 0, files, number);
    }
    damage.objects += w.unreadable;
    // Revision metadata root (role 4): last change of the page.
    let mut modified = sp
        .root(&chain, 4)
        .and_then(|m| sp.lookup(&chain, &m))
        .and_then(|o| match &o.body {
            Body::Props(p) => p.int(pid::LAST_MODIFIED_TIMESTAMP).and_then(filetime),
            _ => None,
        });
    let newest = w.body.iter().filter_map(|p| p.modified).max();
    let (mut modified_source, mut modified_stored) = (None, None);
    if newest.is_some() && newest > modified {
        modified_stored = modified;
        modified = newest;
        modified_source = Some(SOURCE_LATEST_PARAGRAPH);
    }
    let mut created_source = None;
    if created.is_none() {
        created = w.body.iter().filter_map(|p| p.modified).min();
        created_source = created.map(|_| SOURCE_EARLIEST_PARAGRAPH);
    }
    let current: HashSet<&str> = w
        .body
        .iter()
        .map(|p| p.text.as_str())
        .chain(w.title.iter().map(String::as_str))
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let history: Vec<Paragraph> = all_texts(sp)
        .into_iter()
        .filter(|p| !current.contains(p.text.as_str()) && seen.insert(p.text.clone()))
        .collect();
    if w.body.is_empty() && w.title.is_empty() && title.is_none() && history.is_empty() {
        return None;
    }
    Some(Page {
        number,
        id: sp.gosid.guid.to_string(),
        title,
        level,
        created,
        created_source,
        modified,
        modified_source,
        modified_stored,
        authors: w.authors.into_iter().collect(),
        linked,
        paragraphs: w.body,
        title_lines: w.title,
        links: w.links,
        files: w.files,
        history,
        revisions: sp.revisions.len(),
    })
}

/// A page whose current revision is damaged: the texts its object space still holds.
fn page_without_revision(
    sp: &Space<'_>,
    linked: bool,
    number: usize,
    damage: &mut Damage,
) -> Option<Page> {
    let mut seen = HashSet::new();
    let history: Vec<Paragraph> = all_texts(sp)
        .into_iter()
        .filter(|p| seen.insert(p.text.clone()))
        .collect();
    if linked || !history.is_empty() {
        damage.pages += 1;
    }
    if history.is_empty() {
        return None;
    }
    Some(Page {
        number,
        id: sp.gosid.guid.to_string(),
        title: None,
        level: None,
        created: None,
        created_source: None,
        modified: None,
        modified_source: None,
        modified_stored: None,
        authors: Vec::new(),
        linked,
        paragraphs: Vec::new(),
        title_lines: Vec::new(),
        links: Vec::new(),
        files: Vec::new(),
        history,
        revisions: sp.revisions.len(),
    })
}

fn toc(doc: &mut Document, spaces: &[Space<'_>], root: Option<ExGuid>) {
    let Some(sp) = spaces.iter().find(|s| Some(s.gosid) == root) else {
        return;
    };
    let Some(rev) = sp.current(1) else { return };
    let mut w = Walk::new(sp, rev);
    let mut scratch = Files {
        stored: &HashMap::new(),
        by_ref: HashMap::new(),
        list: Vec::new(),
    };
    if let Some(r) = sp.root(&w.chain.clone(), 1) {
        w.visit(r, &Ctx::default(), 0, &mut scratch, 0);
    }
    if w.unreadable > 0 && !doc.encrypted {
        doc.warnings.push(format!(
            "{} entry object(s) of the table of contents not readable: sections may be missing",
            w.unreadable
        ));
    }
    let mut entries = w.toc;
    entries.sort_by_key(|e| e.order.unwrap_or(u64::MAX));
    // Names only earlier revisions hold.
    for o in &sp.objects {
        if let Body::Props(p) = &o.body
            && let Some(name) = string(p, pid::FOLDER_CHILD_FILENAME)
            && !entries.iter().any(|e| e.name == name)
        {
            entries.push(TocEntry {
                name,
                file_guid: guid_prop(p, pid::FILE_IDENTITY_GUID),
                order: p.int(pid::NOTEBOOK_ELEMENT_ORDERING_ID),
                current: false,
            });
        }
    }
    doc.sections = entries;
}
