//! git extractor: the commits of a git repository, one row per commit. Some messengers keep each
//! conversation as a git repository whose commits are the messages (Jami: one commit per
//! message, the message JSON as the commit message).
//!
//! The matched file is the repository's `HEAD` (`…/.git/HEAD` or `HEAD` of a bare
//! repository); the objects are read from the image next to it: loose objects
//! (`objects/xx/…`, zlib) and pack files (`objects/pack/*.pack`, with offset and reference deltas).
//! All commits found are reported – also those no reference leads to any more (`reachable`
//! false: rewritten or deleted history that has not been cleaned up yet).
//!
//! Columns: `commit` (SHA-1), `tree`, `parents` (space-separated), `author_name`,
//! `author_email`, `author_time` (Unix seconds), `author_tz` (`+0200`), `committer_name`,
//! `committer_email`, `committer_time`, `committer_tz`, `message`, `signed`, `reachable`,
//! `repo` (folder name of the repository), `repo_path`.
//! With `layout: jami` additionally the `jami_*` columns of [`super::jami`].

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::value::Value;
use flate2::read::ZlibDecoder;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::io::Read;

pub struct GitExtractor;

/// Largest object that is inflated (commits are small; blobs are skipped where possible).
const MAX_OBJECT: u64 = 64 << 20;
/// Largest pack file that is read.
const MAX_PACK: u64 = 512 << 20;
/// Inflated objects kept as delta bases, in bytes.
const MAX_BASES: usize = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commit,
    Tree,
    Blob,
    Tag,
}

impl Kind {
    fn from_code(c: u8) -> Option<Kind> {
        Some(match c {
            1 => Kind::Commit,
            2 => Kind::Tree,
            3 => Kind::Blob,
            4 => Kind::Tag,
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Kind::Commit => "commit",
            Kind::Tree => "tree",
            Kind::Blob => "blob",
            Kind::Tag => "tag",
        }
    }
}

fn inflate(data: &[u8], limit: u64) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    ZlibDecoder::new(data)
        .take(limit + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() as u64 <= limit).then_some(out)
}

/// Inflates a zlib stream at the start of `data`; returns the content and the compressed length.
fn inflate_prefix(data: &[u8], limit: u64) -> Option<(Vec<u8>, usize)> {
    let mut d = ZlibDecoder::new(data);
    let mut out = Vec::new();
    (&mut d).take(limit + 1).read_to_end(&mut out).ok()?;
    if out.len() as u64 > limit {
        return None;
    }
    Some((out, d.total_in() as usize))
}

fn sha1_hex(kind: Kind, body: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(format!("{} {}\0", kind.name(), body.len()).as_bytes());
    h.update(body);
    crate::bytes::hex(&h.finalize())
}

/// Loose object: `<kind> <len>\0<body>` (zlib).
fn parse_loose(raw: &[u8]) -> Option<(Kind, Vec<u8>)> {
    let data = inflate(raw, MAX_OBJECT)?;
    let nul = data.iter().position(|&b| b == 0)?;
    let head = std::str::from_utf8(&data[..nul]).ok()?;
    let (kind, _len) = head.split_once(' ')?;
    let kind = match kind {
        "commit" => Kind::Commit,
        "tree" => Kind::Tree,
        "blob" => Kind::Blob,
        "tag" => Kind::Tag,
        _ => return None,
    };
    Some((kind, data[nul + 1..].to_vec()))
}

/// Applies a git delta to `base`.
fn apply_delta(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    fn varint(d: &[u8], i: &mut usize) -> Option<usize> {
        let mut v = 0usize;
        let mut shift = 0;
        loop {
            let b = *d.get(*i)?;
            *i += 1;
            v |= ((b & 0x7f) as usize) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
            shift += 7;
            if shift > 56 {
                return None;
            }
        }
    }
    let mut i = 0;
    let src_len = varint(delta, &mut i)?;
    let dst_len = varint(delta, &mut i)?;
    if src_len != base.len() || dst_len as u64 > MAX_OBJECT {
        return None;
    }
    let mut out = Vec::with_capacity(dst_len);
    while i < delta.len() {
        let op = delta[i];
        i += 1;
        if op & 0x80 != 0 {
            let mut off = 0usize;
            let mut size = 0usize;
            for bit in 0..4 {
                if op & (1 << bit) != 0 {
                    off |= (*delta.get(i)? as usize) << (8 * bit);
                    i += 1;
                }
            }
            for bit in 0..3 {
                if op & (0x10 << bit) != 0 {
                    size |= (*delta.get(i)? as usize) << (8 * bit);
                    i += 1;
                }
            }
            if size == 0 {
                size = 0x10000;
            }
            out.extend_from_slice(base.get(off..off.checked_add(size)?)?);
        } else if op != 0 {
            let n = op as usize;
            out.extend_from_slice(delta.get(i..i + n)?);
            i += n;
        } else {
            return None;
        }
    }
    (out.len() == dst_len).then_some(out)
}

/// Length of the zlib stream at the start of `data`, without keeping its content (objects larger
/// than [`MAX_OBJECT`]); `None` if it is damaged or the budget of the activity is exceeded.
fn skip_stream(data: &[u8]) -> Option<usize> {
    let mut d = ZlibDecoder::new(data);
    let mut buf = vec![0u8; 1 << 16];
    while d.read(&mut buf).ok()? > 0 {
        flown6_guard::check().ok()?;
    }
    Some(d.total_in() as usize)
}

/// Can a loose object that did not parse have been a commit (or a tag)? Yes, unless its start
/// says otherwise.
fn may_be_commit(raw: &[u8]) -> bool {
    let mut head = [0u8; 5];
    match ZlibDecoder::new(raw).read_exact(&mut head) {
        Ok(()) => &head != b"blob " && &head != b"tree ",
        Err(_) => true,
    }
}

/// Commits and annotated tags of a pack file.
#[derive(Debug, Default)]
struct Pack {
    objects: Vec<(Kind, Vec<u8>)>,
    /// Objects not read: everything behind a damaged spot, and deltas without their base (unless
    /// it is known to be a file or a directory).
    unread: usize,
}

/// Objects of a pack file, in file order; deltas resolved where the base is available.
fn parse_pack(data: &[u8], loose: &HashMap<String, (Kind, Vec<u8>)>) -> Pack {
    let mut pack = Pack::default();
    if data.len() < 12 || &data[..4] != b"PACK" {
        pack.unread = 1;
        return pack;
    }
    let count = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let read = read_objects(data, count, loose, &mut pack);
    pack.unread += count - read;
    pack
}

/// Reads up to `count` objects into `pack`; returns how many until the end or a damaged spot.
fn read_objects(
    data: &[u8],
    count: usize,
    loose: &HashMap<String, (Kind, Vec<u8>)>,
    pack: &mut Pack,
) -> usize {
    // Inflated objects by offset (bases for offset deltas) and by SHA-1 (reference deltas).
    let mut by_off: HashMap<usize, (Kind, std::rc::Rc<Vec<u8>>)> = HashMap::new();
    let mut by_sha: HashMap<String, usize> = HashMap::new();
    let mut kept = 0usize;
    let mut pos = 12usize;
    // Kinds by offset, also of objects not kept.
    let mut kinds: HashMap<usize, Kind> = HashMap::new();
    for done in 0..count {
        let start = pos;
        let Some(&b0) = data.get(pos) else {
            return done;
        };
        pos += 1;
        let code = (b0 >> 4) & 7;
        let mut size = (b0 & 0x0f) as u64;
        let mut shift = 4;
        let mut b = b0;
        while b & 0x80 != 0 {
            let Some(&n) = data.get(pos) else { return done };
            b = n;
            pos += 1;
            size |= ((b & 0x7f) as u64) << shift;
            shift += 7;
            if shift > 60 {
                return done;
            }
        }
        let resolved: Option<(Kind, Vec<u8>)> = match code {
            1..=4 => {
                if let Some(k) = Kind::from_code(code) {
                    kinds.insert(start, k);
                }
                if size > MAX_OBJECT {
                    let Some(used) = skip_stream(&data[pos..]) else {
                        return done;
                    };
                    pos += used;
                    // A file of this size; there is no such commit.
                    continue;
                }
                let Some((body, used)) = inflate_prefix(&data[pos..], size) else {
                    return done;
                };
                pos += used;
                Kind::from_code(code).map(|k| (k, body))
            }
            6 => {
                // Offset delta: negative offset to the base, encoded with a +1 per further byte.
                let Some(&c0) = data.get(pos) else {
                    return done;
                };
                pos += 1;
                let mut rel = (c0 & 0x7f) as usize;
                let mut c = c0;
                while c & 0x80 != 0 {
                    let Some(&n) = data.get(pos) else { return done };
                    c = n;
                    pos += 1;
                    // Beyond the file: no base.
                    if rel > data.len() {
                        return done;
                    }
                    rel = ((rel + 1) << 7) | (c & 0x7f) as usize;
                }
                if size > MAX_OBJECT {
                    return done;
                }
                let Some((delta, used)) = inflate_prefix(&data[pos..], size) else {
                    return done;
                };
                pos += used;
                let base_off = start.checked_sub(rel);
                if let Some(k) = base_off.and_then(|o| kinds.get(&o)) {
                    kinds.insert(start, *k);
                }
                base_off.and_then(|base_off| {
                    let (k, base) = by_off.get(&base_off)?;
                    Some((*k, apply_delta(base, &delta)?))
                })
            }
            7 => {
                let Some(base_sha) = data.get(pos..pos + 20).map(crate::bytes::hex) else {
                    return done;
                };
                pos += 20;
                if size > MAX_OBJECT {
                    return done;
                }
                let Some((delta, used)) = inflate_prefix(&data[pos..], size) else {
                    return done;
                };
                pos += used;
                let base = by_sha
                    .get(&base_sha)
                    .and_then(|o| by_off.get(o))
                    .map(|(k, b)| (*k, b.clone()))
                    .or_else(|| {
                        loose
                            .get(&base_sha)
                            .map(|(k, b)| (*k, std::rc::Rc::new(b.clone())))
                    });
                base.and_then(|(k, b)| Some((k, apply_delta(&b, &delta)?)))
            }
            _ => return done,
        };
        if resolved.is_none() && !matches!(kinds.get(&start), Some(Kind::Blob | Kind::Tree)) {
            pack.unread += 1;
        }
        if let Some((k, body)) = resolved {
            kinds.insert(start, k);
            let sha = sha1_hex(k, &body);
            let body = std::rc::Rc::new(body);
            if kept + body.len() <= MAX_BASES {
                kept += body.len();
                by_off.insert(start, (k, body.clone()));
                by_sha.insert(sha, start);
            }
            if matches!(k, Kind::Commit | Kind::Tag) {
                pack.objects.push((k, (*body).clone()));
            }
        }
    }
    count
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Commit {
    pub sha: String,
    pub tree: String,
    pub parents: Vec<String>,
    pub author: Option<Person>,
    pub committer: Option<Person>,
    pub message: String,
    pub signed: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Person {
    pub name: String,
    pub email: String,
    pub time: Option<i64>,
    pub tz: String,
}

/// `Name <email> 1700000000 +0200`
fn person(s: &str) -> Person {
    let (name, rest) = s.split_once('<').unwrap_or((s, ""));
    let (email, rest) = rest.split_once('>').unwrap_or((rest, ""));
    let mut it = rest.split_whitespace();
    Person {
        name: name.trim().to_string(),
        email: email.trim().to_string(),
        time: it.next().and_then(|t| t.parse().ok()),
        tz: it.next().unwrap_or_default().to_string(),
    }
}

/// The object an annotated tag points to.
fn tag_target(body: &[u8]) -> Option<String> {
    let line = body.strip_prefix(b"object ")?.get(..40)?;
    line.iter()
        .all(u8::is_ascii_hexdigit)
        .then(|| String::from_utf8_lossy(line).to_ascii_lowercase())
}

pub(crate) fn parse_commit(sha: String, body: &[u8]) -> Commit {
    let text = String::from_utf8_lossy(body);
    let (head, message) = text.split_once("\n\n").unwrap_or((&text, ""));
    let mut c = Commit {
        sha,
        message: message.strip_suffix('\n').unwrap_or(message).to_string(),
        ..Default::default()
    };
    for line in head.lines() {
        if line.starts_with(' ') {
            continue; // continuation of a multi-line header (gpgsig)
        }
        let (k, v) = line.split_once(' ').unwrap_or((line, ""));
        match k {
            "tree" => c.tree = v.to_string(),
            "parent" => c.parents.push(v.to_string()),
            "author" => c.author = Some(person(v)),
            "committer" => c.committer = Some(person(v)),
            "gpgsig" | "gpgsig-sha256" => c.signed = true,
            _ => {}
        }
    }
    c
}

impl Extractor for GitExtractor {
    fn rows(
        &self,
        _file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let git_dir = super::leveldb::parent_dir(&ctx.entry.path).to_string();
        let prefix = if git_dir.is_empty() {
            String::new()
        } else {
            format!("{git_dir}/")
        };
        let repo_path = git_dir
            .strip_suffix("/.git")
            .unwrap_or(&git_dir)
            .to_string();
        let repo = repo_path
            .rsplit('/')
            .next()
            .unwrap_or(&repo_path)
            .to_string();
        let read = |path: &str, limit: u64| -> Option<Vec<u8>> {
            let mut r = ctx.image.open(path).ok()?;
            let mut v = Vec::new();
            (&mut r).take(limit + 1).read_to_end(&mut v).ok()?;
            (v.len() as u64 <= limit).then_some(v)
        };
        // References: HEAD, refs/**, packed-refs.
        let mut tips: Vec<String> = Vec::new();
        let mut loose: HashMap<String, (Kind, Vec<u8>)> = HashMap::new();
        let mut packs: Vec<String> = Vec::new();
        // What could not be read: loose objects, packs over the limit, objects in packs.
        let (mut bad_loose, mut large_packs, mut unread) = (0usize, 0usize, 0usize);
        for e in super::entries_under(ctx.image, &prefix) {
            let Some(rel) = e.path.strip_prefix(&prefix) else {
                continue;
            };
            if let Some(obj) = rel.strip_prefix("objects/") {
                if let Some(p) = obj.strip_prefix("pack/") {
                    if p.ends_with(".pack") {
                        if e.size <= MAX_PACK {
                            packs.push(e.path.clone());
                        } else {
                            large_packs += 1;
                        }
                    }
                    continue;
                }
                let name: String = obj.chars().filter(|c| *c != '/').collect();
                if name.len() == 40
                    && name.bytes().all(|b| b.is_ascii_hexdigit())
                    && e.size <= MAX_OBJECT
                {
                    let raw = read(&e.path, MAX_OBJECT);
                    match raw.as_deref().and_then(parse_loose) {
                        Some((k, body)) => {
                            loose.insert(name.to_ascii_lowercase(), (k, body));
                        }
                        None => bad_loose += usize::from(raw.is_none_or(|r| may_be_commit(&r))),
                    }
                }
            } else if rel == "HEAD" || rel.starts_with("refs/") || rel == "packed-refs" {
                let Some(text) = read(&e.path, 1 << 20) else {
                    continue;
                };
                for line in String::from_utf8_lossy(&text).lines() {
                    // `^<sha>` in packed-refs: what the tag in the line before points to.
                    let line = line.trim().trim_start_matches('^');
                    // `ref: <target>`: the target lies under refs/ and is read there.
                    if line.starts_with("ref: ") {
                        continue;
                    }
                    if let Some(sha) = line.split_whitespace().next()
                        && sha.len() == 40
                        && sha.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        tips.push(sha.to_ascii_lowercase());
                    }
                }
            }
        }
        let mut commits: Vec<Commit> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        // Annotated tag → what it points to.
        let mut tags: HashMap<String, String> = HashMap::new();
        for (sha, (k, body)) in &loose {
            if *k == Kind::Tag
                && let Some(t) = tag_target(body)
            {
                tags.insert(sha.clone(), t);
            }
            if *k == Kind::Commit && seen.insert(sha.clone()) {
                commits.push(parse_commit(sha.clone(), body));
            }
        }
        for p in &packs {
            let Some(data) = read(p, MAX_PACK) else {
                ctx.report.borrow_mut().note(format!(
                    "git: pack file {p} not readable, its commits are missing"
                ));
                continue;
            };
            let pack = parse_pack(&data, &loose);
            unread += pack.unread;
            for (k, body) in pack.objects {
                let sha = sha1_hex(k, &body);
                if k == Kind::Tag {
                    tags.extend(tag_target(&body).map(|t| (sha, t)));
                } else if seen.insert(sha.clone()) {
                    commits.push(parse_commit(sha, &body));
                }
            }
        }
        {
            let mut report = ctx.report.borrow_mut();
            if bad_loose + unread > 0 {
                report.note(format!(
                    "git: {} object(s) not readable (damaged), commits may be missing",
                    bad_loose + unread
                ));
            }
            if large_packs > 0 {
                report.note(format!(
                    "git: {large_packs} pack file(s) over {} MiB not read, their commits are missing",
                    MAX_PACK >> 20
                ));
            }
        }
        if commits.is_empty() && large_packs == 0 && loose.is_empty() && packs.is_empty() {
            return Err(ExtractError::format(
                "git",
                format!("no git objects in `{git_dir}`"),
            ));
        }
        // Reachable from a reference.
        let by_sha: HashMap<&str, &Commit> = commits.iter().map(|c| (c.sha.as_str(), c)).collect();
        let mut reachable: HashSet<&str> = HashSet::new();
        let mut todo: Vec<&str> = tips.iter().map(String::as_str).collect();
        let mut peeled: HashSet<&str> = HashSet::new();
        while let Some(s) = todo.pop() {
            // Tag objects can point to each other in a crafted repository: each one once.
            if let Some(t) = tags.get(s)
                && peeled.insert(s)
            {
                todo.push(t.as_str());
            }
            if let Some(c) = by_sha.get(s)
                && reachable.insert(c.sha.as_str())
            {
                todo.extend(c.parents.iter().map(String::as_str));
            }
        }
        let reachable: HashSet<String> = reachable.into_iter().map(str::to_string).collect();
        // Oldest first; equal times by SHA (deterministic).
        commits.sort_by(|a, b| {
            let t = |c: &Commit| c.committer.as_ref().and_then(|p| p.time).unwrap_or(0);
            t(a).cmp(&t(b)).then_with(|| a.sha.cmp(&b.sha))
        });
        let jami = (spec.layout.as_deref() == Some("jami"))
            .then(|| super::jami::Swarm::load(ctx, &repo_path, &commits));
        for (i, c) in commits.into_iter().enumerate() {
            let mut m = IndexMap::new();
            let person = |m: &mut IndexMap<String, Value>, role: &str, p: &Option<Person>| {
                let p = p.as_ref();
                m.insert(
                    format!("{role}_name"),
                    p.map_or(Value::Null, |p| Value::Text(p.name.clone())),
                );
                m.insert(
                    format!("{role}_email"),
                    p.map_or(Value::Null, |p| Value::Text(p.email.clone())),
                );
                m.insert(
                    format!("{role}_time"),
                    p.and_then(|p| p.time).map_or(Value::Null, Value::Int),
                );
                m.insert(
                    format!("{role}_tz"),
                    p.map_or(Value::Null, |p| Value::Text(p.tz.clone())),
                );
            };
            m.insert("commit".into(), Value::Text(c.sha.clone()));
            m.insert("tree".into(), Value::Text(c.tree.clone()));
            m.insert("parents".into(), Value::Text(c.parents.join(" ")));
            person(&mut m, "author", &c.author);
            person(&mut m, "committer", &c.committer);
            m.insert("message".into(), Value::Text(c.message.clone()));
            m.insert("signed".into(), Value::Bool(c.signed));
            m.insert("reachable".into(), Value::Bool(reachable.contains(&c.sha)));
            m.insert("repo".into(), Value::Text(repo.clone()));
            m.insert("repo_path".into(), Value::Text(repo_path.clone()));
            if let Some(j) = &jami {
                j.columns(ctx, &c, &mut m);
            }
            emit(Row {
                source_ref: format!("commit:{}", c.sha),
                node: Value::Map(m),
                key: Some(c.sha),
                index: Some(i),
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn zlib(b: &[u8]) -> Vec<u8> {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn loose(kind: &str, body: &[u8]) -> Vec<u8> {
        let mut v = format!("{kind} {}\0", body.len()).into_bytes();
        v.extend_from_slice(body);
        zlib(&v)
    }

    const C1: &str = "tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor Alice <dev1> 1700000000 +0000\ncommitter Alice <dev1> 1700000000 +0000\n\n{\"body\":\"hi\",\"type\":\"text/plain\"}\n";

    #[test]
    fn parses_loose_commit() {
        let (k, body) = parse_loose(&loose("commit", C1.as_bytes())).unwrap();
        assert_eq!(k, Kind::Commit);
        let c = parse_commit(sha1_hex(k, &body), &body);
        assert_eq!(c.author.as_ref().unwrap().name, "Alice");
        assert_eq!(c.author.as_ref().unwrap().email, "dev1");
        assert_eq!(c.author.as_ref().unwrap().time, Some(1_700_000_000));
        assert_eq!(c.message, "{\"body\":\"hi\",\"type\":\"text/plain\"}");
        assert!(c.parents.is_empty());
        assert_eq!(c.sha.len(), 40);
    }

    /// Whole objects as a pack file.
    fn pack_of(objects: &[(u8, &[u8])]) -> Vec<u8> {
        let mut p = b"PACK\0\0\0\x02".to_vec();
        p.extend((objects.len() as u32).to_be_bytes());
        for (code, body) in objects {
            p.push(0x80 | (code << 4) | (body.len() & 15) as u8);
            let mut n = body.len() >> 4;
            while n > 0x7f {
                p.push(0x80 | (n & 0x7f) as u8);
                n >>= 7;
            }
            p.push(n as u8);
            p.extend(zlib(body));
        }
        p
    }

    /// A damaged object ends the pack; what is missing is counted.
    #[test]
    fn damaged_pack_counts_what_is_missing() {
        let c2 = C1.replace("hi", "a second message");
        let blob = vec![7u8; 5000];
        let objects: [(u8, &[u8]); 3] = [(1, C1.as_bytes()), (3, &blob), (1, c2.as_bytes())];
        let whole = pack_of(&objects);
        let p = parse_pack(&whole, &HashMap::new());
        assert_eq!((p.objects.len(), p.unread), (2, 0));
        let mut bad = whole.clone();
        // Header of the second object's zlib stream.
        let at = pack_of(&objects[..1]).len() + 3;
        bad[at] ^= 0xFF;
        let p = parse_pack(&bad, &HashMap::new());
        assert_eq!((p.objects.len(), p.unread), (1, 2));
        assert_eq!(parse_pack(b"no pack file", &HashMap::new()).unread, 1);
    }

    /// A commit only an annotated tag leads to is reachable; a damaged loose object is noted.
    #[test]
    fn commits_behind_annotated_tags_are_reachable() {
        let dir = tempfile::tempdir().unwrap();
        let put = |rel: String, data: &[u8]| {
            let p = dir.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        };
        let object = |sha: &str| format!("r/.git/objects/{}/{}", &sha[..2], &sha[2..]);
        let commit = sha1_hex(Kind::Commit, C1.as_bytes());
        put(object(&commit), &loose("commit", C1.as_bytes()));
        let tag = format!("object {commit}\ntype commit\ntag v1\n\nfirst\n");
        let tag_sha = sha1_hex(Kind::Tag, tag.as_bytes());
        put(object(&tag_sha), &loose("tag", tag.as_bytes()));
        let lost = sha1_hex(Kind::Commit, C1.replace("hi", "x").as_bytes());
        put(object(&lost), &loose("commit", C1.as_bytes())[..20]);
        put("r/.git/HEAD".into(), b"ref: refs/heads/main\n");
        put("r/.git/refs/tags/v1".into(), tag_sha.as_bytes());

        let img = flown6_image::open_image(dir.path()).unwrap();
        let entry = img.entry("r/.git/HEAD").unwrap().clone();
        let spec: Source = serde_yaml::from_str("kind: git\npath_glob: \"**/HEAD\"").unwrap();
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let mut f = img.open("r/.git/HEAD").unwrap();
        let mut rows = Vec::new();
        GitExtractor
            .rows(&mut *f, &spec, &ctx, &mut |r| {
                let Value::Map(m) = r.node else {
                    panic!("map");
                };
                rows.push((m["commit"].clone(), m["reachable"].clone()));
                Ok(())
            })
            .unwrap();
        assert_eq!(rows, [(Value::Text(commit), Value::Bool(true))]);
        assert_eq!(
            ctx.report.into_inner().notes,
            ["git: 1 object(s) not readable (damaged), commits may be missing"]
        );
    }

    #[test]
    fn pack_with_offset_delta() {
        // Base commit, then a second commit as offset delta of the first.
        let base = C1.as_bytes();
        let target = C1.replace("hi", "ho");
        let target = target.as_bytes();
        // Delta: copy everything up to "hi", insert "ho", copy the rest.
        let at = C1.find("hi").unwrap();
        let mut delta = vec![base.len() as u8 | 0x80, (base.len() >> 7) as u8];
        delta.extend([target.len() as u8 | 0x80, (target.len() >> 7) as u8]);
        delta.extend([0x80 | 0x10, at as u8]); // copy offset 0, size `at`
        delta.extend([2, b'h', b'o']);
        let rest = base.len() - at - 2;
        delta.extend([0x80 | 0x01 | 0x10, (at + 2) as u8, rest as u8]);
        assert_eq!(apply_delta(base, &delta).unwrap(), target);
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x02".to_vec();
        let header = |code: u8, size: usize| -> Vec<u8> {
            let mut v = vec![(code << 4) | (size & 0x0f) as u8 | 0x80];
            let mut s = size >> 4;
            loop {
                let b = (s & 0x7f) as u8;
                s >>= 7;
                if s == 0 {
                    v.push(b);
                    break;
                }
                v.push(b | 0x80);
            }
            v
        };
        let first = pack.len();
        pack.extend(header(1, base.len()));
        pack.extend(zlib(base));
        let second = pack.len();
        pack.extend(header(6, delta.len()));
        let rel = second - first;
        assert!(rel < 0x80);
        pack.push(rel as u8);
        pack.extend(zlib(&delta));
        let objs = parse_pack(&pack, &HashMap::new()).objects;
        assert_eq!(objs.len(), 2);
        assert_eq!(objs[1].1, target);
    }

    #[test]
    fn person_without_time() {
        let p = person("Bob <b@x>");
        assert_eq!(
            (p.name.as_str(), p.email.as_str(), p.time),
            ("Bob", "b@x", None)
        );
    }
}
