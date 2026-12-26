//! Earlier states of a SQLite database from its WAL: rows that existed in an earlier state
//! but are missing in the current one are deleted – they are taken over and marked
//! (canonical-data-layer Q3). Likewise earlier contents of rows that still exist but were changed
//! since (an edited message): every earlier version is a recovered record of its own (ADR 0088).
//!
//! Rows whose content exists only in the WAL, not in the main file (committed but not yet
//! checkpointed), are reported by their `source_ref` ([`History::wal_only`]; `artifacts.origin =
//! 'wal'`). What limits the history (state cap, commits that cannot be applied, frames of an
//! older WAL generation, an unfinished transaction) is reported as notes ([`History::notes`]),
//! never dropped silently.
//!
//! States: the main file without WAL (its content before the changes in the WAL) and the state after every
//! commit in the WAL except the last (= current state). Each state is built in memory and
//! read with the same query. Matching is via the rowid of the grain table, or for queries without
//! rowid (aggregates, `DISTINCT`, `WITH`, views, …) via the value of the `key: true` field
//! (`key:<value>`, [`super::sqlite::Provenance`]); rows with neither (`row:<n>`) get no history. Of several earlier versions of a
//! deleted row, the most recent one wins. Not read: WAL frames of older generations (different
//! salt), whose order cannot be determined reliably.
//!
//! In addition there is the state `carved` ([`super::sqlite_carve`]): the current state plus deleted rows
//! whose cells are still intact in the unallocated space of the file. It needs no WAL.

use super::{Emit, ExtractError, Row};
use rusqlite::{Connection, OpenFlags};
use std::collections::{HashMap, HashSet};

/// Identity of a row across states: its rowid (`rowid:<n>`) or the value of its key field
/// (`key:<value>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Ident {
    Rowid(i64),
    Key(String),
}

impl Ident {
    fn source_ref(&self) -> String {
        match self {
            Ident::Rowid(id) => format!("rowid:{id}"),
            Ident::Key(k) => format!("{}{k}", super::sqlite::KEY_REF),
        }
    }
}

/// Current state: identities and contents of the delivered rows.
#[derive(Default)]
pub struct Current {
    /// Identities of the rows with `source_ref = rowid:<n>` or `key:<value>`; positional
    /// references (`row:<n>`) get no history and are not remembered.
    rowids: HashSet<Ident>,
    /// Identity and content of those rows: an earlier state with the same identity and other
    /// content is an earlier version.
    pairs: HashSet<(Ident, u64)>,
    contents: HashSet<u64>,
}

impl Current {
    pub fn add(&mut self, r: &Row) {
        self.add_parts(&r.source_ref, &r.node);
    }

    /// Like [`Current::add`], with reference and content separate (without copying the row).
    pub fn add_parts(&mut self, source_ref: &str, node: &crate::value::Value) {
        let h = content_hash(node);
        if let Some(id) = rowid_of(source_ref) {
            self.rowids.insert(id.clone());
            self.pairs.insert((id, h));
        }
        self.contents.insert(h);
    }
}

fn rowid_of(source_ref: &str) -> Option<Ident> {
    if let Some(k) = source_ref.strip_prefix(super::sqlite::KEY_REF) {
        return Some(Ident::Key(k.to_string()));
    }
    source_ref
        .strip_prefix("rowid:")?
        .parse()
        .ok()
        .map(Ident::Rowid)
}

/// Content of a row without provenance: equal if all columns are equal. Runs for every row
/// of every SQLite query, therefore directly over the tree instead of via a JSON representation (which would
/// hash every blob with SHA-256).
fn content_hash(v: &crate::value::Value) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    hash_value(v, &mut h);
    h.finish()
}

fn hash_value(v: &crate::value::Value, h: &mut impl std::hash::Hasher) {
    use crate::value::Value;
    use std::hash::Hash;
    match v {
        Value::Null => h.write_u8(0),
        Value::Bool(b) => {
            h.write_u8(1);
            h.write_u8(u8::from(*b));
        }
        Value::Int(i) => {
            h.write_u8(2);
            h.write_i64(*i);
        }
        Value::Float(f) => {
            h.write_u8(3);
            h.write_u64(f.to_bits());
        }
        Value::Text(s) => {
            h.write_u8(4);
            s.hash(h);
        }
        Value::Bytes(b) => {
            h.write_u8(5);
            b.hash(h);
        }
        Value::Date(d) => {
            h.write_u8(6);
            h.write_i128(*d);
        }
        Value::List(l) => {
            h.write_u8(7);
            h.write_usize(l.len());
            for x in l {
                hash_value(x, h);
            }
        }
        Value::Map(m) => {
            h.write_u8(8);
            h.write_usize(m.len());
            for (k, x) in m {
                k.hash(h);
                hash_value(x, h);
            }
        }
        Value::Proto(p) => {
            h.write_u8(9);
            p.to_json().to_string().hash(h);
        }
    }
}

/// Prefix of the `source_ref` of recovered rows: `recovered:<state>:rowid:<n>`.
pub const PREFIX: &str = "recovered:";

/// Maximum number of states per file and maximum product of states and DB size.
const MAX_STATES: usize = 2_000;
const MAX_BYTES: u64 = 4 << 30;

/// State for `source_ref`: `main` (main file without WAL) or `wal<commit>` (1-based).
fn label(commit: Option<usize>) -> String {
    commit.map_or_else(|| "main".to_string(), |c| format!("wal{c}"))
}

/// What reading the WAL history of a file found besides the recovered rows.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct History {
    /// Recovered rows delivered.
    pub found: usize,
    /// `source_ref`s of rows – current ones (`rowid:<n>`) and recovered ones
    /// (`recovered:wal<k>:rowid:<n>`) – whose content is not in the main file, only in the WAL.
    /// Empty if the main file's state could not be read (then it cannot be told).
    pub wal_only: Vec<String>,
    /// Limits of the history for this file, as readable sentences (run report, `description_files`).
    pub notes: Vec<String>,
}

/// Reads earlier states and reports rows whose rowid is missing in the current state, and earlier
/// versions of rows that still exist; returns the number of recovered rows.
pub fn recover(
    main: &[u8],
    wal: &[u8],
    query: &str,
    current: &Current,
    emit: &mut Emit<'_>,
) -> Result<usize, ExtractError> {
    let prov = super::sqlite::Provenance::default();
    recover_with(main, wal, query, &prov, current, &|_| {}, emit).map(|h| h.found)
}

/// Notes on the end of the WAL that no state contains: frames after the last valid one (another
/// salt = an older WAL generation, or a broken checksum) and frames of a transaction without
/// a commit.
fn tail_notes(wal: &[u8], w: &crate::wal::Wal) -> Vec<String> {
    use crate::wal::{FRAME_HEADER, HEADER};
    let mut notes = Vec::new();
    let ps = w.page_size;
    let frame = FRAME_HEADER + ps;
    let uncommitted = w
        .frames
        .iter()
        .rev()
        .take_while(|f| f.commit_pages == 0)
        .count();
    if uncommitted > 0 {
        notes.push(format!(
            "WAL: {uncommitted} frame(s) of a transaction without commit at the end were not read (not part of any committed state)"
        ));
    }
    let off = HEADER + w.frames.len() * frame;
    if off + frame <= wal.len() {
        let rest = &wal[off..];
        // A zero-filled rest (preallocated or reset WAL) holds nothing.
        if rest.iter().any(|&b| b != 0) {
            let left = rest.len() / frame;
            let why = if rest[8..16] != wal[16..24] {
                "an older WAL generation (other salt); their order cannot be determined reliably"
            } else {
                "the checksum chain breaks there"
            };
            notes.push(format!(
                "WAL: {left} frame(s) after the last valid frame were not read: {why}"
            ));
        }
    }
    notes
}

/// Like [`recover`]; `setup` prepares every connection to a state before the query (e.g. the
/// temporary views for `source.optional_columns`, without which the query would not run on an older schema
/// and the state would deliver nothing).
#[allow(clippy::too_many_arguments)]
pub fn recover_with(
    main: &[u8],
    wal: &[u8],
    query: &str,
    prov: &super::sqlite::Provenance,
    current: &Current,
    setup: &dyn Fn(&Connection),
    emit: &mut Emit<'_>,
) -> Result<History, ExtractError> {
    let mut history = History::default();
    let Some(w) = crate::wal::parse(wal) else {
        if wal.len() >= crate::wal::HEADER {
            history.notes.push(
                "WAL: header not valid (magic, page size or checksum); earlier states not read"
                    .into(),
            );
        }
        return Ok(history);
    };
    let ps = w.page_size;
    history.notes = tail_notes(wal, &w);
    if !main.len().is_multiple_of(ps) {
        history.notes.push(format!(
            "WAL: the main file ({} bytes) is not a multiple of the WAL page size ({ps}); earlier states not read",
            main.len()
        ));
        return Ok(history);
    }
    let commits: Vec<usize> = w
        .frames
        .iter()
        .enumerate()
        .filter(|(_, f)| f.commit_pages > 0)
        .map(|(i, _)| i)
        .collect();
    if commits.is_empty() {
        return Ok(history);
    }
    // States: main file, then every commit except the last (that is the current state).
    // First pass without a copy: how large does a state get, and up to which commit can
    // the frames be applied? Only then is it settled which states are read – every state is
    // a whole database, and a WAL easily has thousands of commits.
    let limit = max_image(main, wal, ps);
    let mut len = main.len();
    let mut next = 0usize;
    let mut usable = 0usize;
    for &last in commits.iter().take(commits.len() - 1) {
        let Some(l) = frames_len(len, &w.frames[next..=last], ps, limit) else {
            break;
        };
        len = l;
        next = last + 1;
        usable += 1;
    }
    if usable + 1 < commits.len() {
        history.notes.push(format!(
            "WAL: commit {} names a page that cannot exist; it and the {} commit(s) after it were not read as earlier states",
            usable + 1,
            commits.len() - usable - 2
        ));
    }
    let has_main = main.len() >= ps;
    let total = usable + usize::from(has_main);
    // Limits: rather the most recent states than none at all.
    let per = len.max(main.len()).max(1) as u64;
    let keep = (MAX_BYTES / per).min(MAX_STATES as u64) as usize;
    let skip = total.saturating_sub(keep);
    if skip > 0 {
        history.notes.push(format!(
            "WAL: {total} earlier states, only the {keep} most recent were read (limit {MAX_STATES} states and {} GiB per file); older deleted or changed rows and the WAL-only marker are missing",
            MAX_BYTES >> 30
        ));
    }
    // The states are built one after another in a single image and read immediately (holding all
    // at the same time cost up to MAX_BYTES of memory per file). For each rowid the
    // row from the most recent state is remembered: (state, position in the result, row).
    let mut latest: HashMap<Ident, (usize, usize, Row)> = HashMap::new();
    // Earlier versions of rows that still exist, by rowid and content: the most recent state
    // that held the version.
    let mut versions: HashMap<(Ident, u64), (usize, usize, Row)> = HashMap::new();
    // rowid and content of the rows in the main file (state 0), if it was read.
    let mut main_pairs: Option<HashSet<(Ident, u64)>> = None;
    let mut failed: Option<ExtractError> = None;
    // Earlier states that could not be read (completely), and why the first one could not.
    let mut unread: (usize, Option<String>) = (0, None);
    let mut read_state = |state: usize, img: &mut [u8]| {
        let Some(conn) = open_memory(img) else {
            unread.0 += 1;
            return;
        };
        setup(&conn);
        let mut n = 0usize;
        let mut pairs = HashSet::new();
        // A state in which the query does not fit (schema even older) delivers nothing.
        let ran = super::sqlite::run_query_with(&conn, query, prov, &mut |r| {
            if let Some(id) = rowid_of(&r.source_ref) {
                if !current.rowids.contains(&id) {
                    if state == 0 {
                        pairs.insert((id.clone(), content_hash(&r.node)));
                    }
                    latest.insert(id, (state, n, r));
                } else {
                    let h = content_hash(&r.node);
                    if state == 0 {
                        pairs.insert((id.clone(), h));
                    }
                    if !current.pairs.contains(&(id.clone(), h)) && !current.contents.contains(&h) {
                        versions.insert((id, h), (state, n, r));
                    }
                }
            }
            n += 1;
            Ok(())
        });
        match ran {
            Ok(()) if state == 0 => main_pairs = Some(pairs),
            Err(e) if !does_not_fit(&e) => {
                unread.0 += 1;
                unread.1.get_or_insert_with(|| e.to_string());
            }
            _ => {}
        }
    };
    let mut img = main.to_vec();
    if has_main && skip == 0 {
        read_state(0, &mut img);
    }
    let mut next = 0usize;
    // Up to MAX_STATES queries without a single read from the image: check the job's budget
    // here. What has been found up to then is delivered, then the error is reported.
    let mut exceeded = None;
    for (n, &last) in commits.iter().enumerate().take(usable) {
        if let Err(e) = flown6_guard::check() {
            exceeded = Some(e);
            break;
        }
        if !apply_frames(&mut img, wal, &w.frames[next..=last], ps, limit) {
            break;
        }
        next = last + 1;
        if n + usize::from(has_main) >= skip {
            read_state(n + 1, &mut img);
        }
    }
    drop(img);
    if unread.0 > 0 {
        let why = unread.1.map(|e| format!(" ({e})")).unwrap_or_default();
        history.notes.push(format!(
            "WAL: {} earlier state(s) could not be read completely{why}; deleted or changed rows may be missing",
            unread.0
        ));
    }
    // Current rows whose rowid and content are not in the main file: only in the WAL.
    if let Some(mp) = &main_pairs {
        let mut ids: Vec<&Ident> = current
            .pairs
            .iter()
            .filter(|p| !mp.contains(p))
            .map(|p| &p.0)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        history
            .wal_only
            .extend(ids.into_iter().map(Ident::source_ref));
    }
    // Most recent state first, within it in the order of the query (a position belongs to one
    // row of one state, so the order is total).
    let mut rows: Vec<(usize, usize, Row)> = latest.into_values().collect();
    rows.extend(versions.into_values());
    rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut seen_content: HashSet<u64> = HashSet::new();
    for (state, _, mut r) in rows {
        // The same content is still in the current state (deleted and reinserted) or was
        // already delivered from a more recent state: nothing is lost, no duplicate.
        let h = content_hash(&r.node);
        if current.contents.contains(&h) || !seen_content.insert(h) {
            continue;
        }
        let in_wal_only = state > 0
            && main_pairs
                .as_ref()
                .is_some_and(|mp| rowid_of(&r.source_ref).is_some_and(|id| !mp.contains(&(id, h))));
        let tag = label(state.checked_sub(1).map(|c| c + 1));
        r.source_ref = format!("{PREFIX}{tag}:{}", r.source_ref);
        if in_wal_only {
            history.wal_only.push(r.source_ref.clone());
        }
        history.found += 1;
        if let Err(e) = emit(r) {
            failed = Some(e);
            break;
        }
    }
    match (failed, exceeded) {
        (Some(e), _) => Err(e),
        (None, Some(e)) => Err(ExtractError::format("sqlite", e.message())),
        (None, None) => Ok(history),
    }
}

/// Current state: main file with all commits of the WAL (without WAL the main file itself, without
/// a copy).
pub fn current_image<'a>(main: &'a [u8], wal: &[u8]) -> std::borrow::Cow<'a, [u8]> {
    use std::borrow::Cow;
    let Some(w) = crate::wal::parse(wal) else {
        return Cow::Borrowed(main);
    };
    let ps = w.page_size;
    if !main.len().is_multiple_of(ps) {
        return Cow::Borrowed(main);
    }
    let limit = max_image(main, wal, ps);
    let mut img: Option<Vec<u8>> = None;
    let mut len = main.len();
    let mut next = 0usize;
    for (i, f) in w.frames.iter().enumerate() {
        if f.commit_pages == 0 {
            continue;
        }
        // Check first, then apply: a commit with an invented page number does not count at all (previously
        // the whole database was copied per commit for this).
        let Some(l) = frames_len(len, &w.frames[next..=i], ps, limit) else {
            break;
        };
        len = l;
        apply_frames(
            img.get_or_insert_with(|| main.to_vec()),
            wal,
            &w.frames[next..=i],
            ps,
            limit,
        );
        next = i + 1;
    }
    img.map_or(Cow::Borrowed(main), Cow::Owned)
}

/// Rows of the state `carved` that are missing in the current state and have not been delivered yet
/// (`delivered`: provenance and content of the recovered rows already reported).
pub fn recover_carved(
    img: &[u8],
    query: &str,
    current: &Current,
    delivered: &Current,
    emit: &mut Emit<'_>,
) -> Result<usize, ExtractError> {
    let cells = super::sqlite_carve::carve(img);
    let prov = super::sqlite::Provenance::default();
    recover_carved_cells(img, &cells, query, &prov, current, delivered, &|_| {}, emit)
        .map(|(n, _)| n)
}

/// Like [`recover_carved`], with cells already searched (the search depends only on the file, not
/// on the query: several descriptions of the same database share it). Also returns why the query
/// ended early on this state, if it did.
#[allow(clippy::too_many_arguments)]
pub fn recover_carved_cells(
    img: &[u8],
    cells: &[super::sqlite_carve::Cell],
    query: &str,
    prov: &super::sqlite::Provenance,
    current: &Current,
    delivered: &Current,
    setup: &dyn Fn(&Connection),
    emit: &mut Emit<'_>,
) -> Result<(usize, Option<String>), ExtractError> {
    let Some(conn) = super::sqlite_carve::open_carved_cells(img, cells) else {
        return Ok((0, None));
    };
    setup(&conn);
    let mut seen_content: HashSet<u64> = HashSet::new();
    let mut found = 0usize;
    let mut failed: Option<ExtractError> = None;
    // The query also returns all current rows: filter immediately instead of collecting them all.
    let res = super::sqlite::run_query_with(&conn, query, prov, &mut |mut r| {
        if failed.is_some() {
            return Ok(());
        }
        let Some(id) = rowid_of(&r.source_ref) else {
            return Ok(());
        };
        if current.rowids.contains(&id) || delivered.rowids.contains(&id) {
            return Ok(());
        }
        // Zeroed free space parses as a cell with rowid 0 and no values: nothing was recovered.
        if id == Ident::Rowid(0) || all_empty(&r.node) {
            return Ok(());
        }
        let h = content_hash(&r.node);
        if current.contents.contains(&h)
            || delivered.contents.contains(&h)
            || !seen_content.insert(h)
        {
            return Ok(());
        }
        r.source_ref = format!("{PREFIX}{}:{}", super::sqlite_carve::STATE, r.source_ref);
        found += 1;
        if let Err(e) = emit(r) {
            failed = Some(e);
            // End the query; the receiver's error is reported below.
            return Err(ExtractError::Query("aborted".into()));
        }
        Ok(())
    });
    match (failed, res) {
        (Some(e), _) => Err(e),
        (None, Err(e)) if !does_not_fit(&e) => Ok((found, Some(e.to_string()))),
        // A query that does not fit the state delivers nothing (as with WAL states).
        (None, _) => Ok((found, None)),
    }
}

/// The query does not fit the schema of a state (an older one): expected, not a read error.
fn does_not_fit(e: &ExtractError) -> bool {
    matches!(e, ExtractError::Uncovered(_))
        || matches!(e, ExtractError::Sql(s) if super::sqlite::schema_mismatch(s))
}

/// A carved row whose columns are all NULL or empty carries no information.
fn all_empty(v: &crate::value::Value) -> bool {
    use crate::value::Value;
    match v {
        Value::Map(m) => m.values().all(|x| match x {
            Value::Null => true,
            Value::Text(t) => t.is_empty(),
            Value::Bytes(b) => b.is_empty(),
            _ => false,
        }),
        _ => false,
    }
}

/// Largest database that main file and WAL together can yield: every new page is in the
/// WAL. Anything beyond that is an invented page number.
fn max_image(main: &[u8], wal: &[u8], ps: usize) -> usize {
    main.len().saturating_add(wal.len()).saturating_add(ps)
}

/// Size of the image after the frames (one commit), without applying them; `None` if
/// [`apply_frames`] would reject them.
fn frames_len(
    mut len: usize,
    frames: &[crate::wal::Frame],
    ps: usize,
    limit: usize,
) -> Option<usize> {
    for f in frames {
        let at = (f.pgno as usize).checked_sub(1)?.saturating_mul(ps);
        let end = at.saturating_add(ps);
        if end > limit {
            return None;
        }
        len = len.max(end);
    }
    if let Some(last) = frames.last() {
        len = len.min((last.commit_pages as usize).saturating_mul(ps));
    }
    Some(len)
}

/// Writes the pages of the frames to `img` and truncates to the size after the last frame (one
/// commit). `false` if a page number is 0 or would lie beyond `limit` bytes – the number comes
/// from the file, and `resize` would otherwise request up to 2^48 bytes.
fn apply_frames(
    img: &mut Vec<u8>,
    wal: &[u8],
    frames: &[crate::wal::Frame],
    ps: usize,
    limit: usize,
) -> bool {
    for f in frames {
        let Some(at) = (f.pgno as usize)
            .checked_sub(1)
            .map(|p| p.saturating_mul(ps))
        else {
            return false;
        };
        let end = at.saturating_add(ps);
        if end > limit {
            return false;
        }
        if img.len() < end {
            img.resize(end, 0);
        }
        img[at..end].copy_from_slice(&wal[f.offset..f.offset + ps]);
    }
    if let Some(last) = frames.last() {
        img.truncate((last.commit_pages as usize).saturating_mul(ps));
    }
    true
}

/// Opens a state in memory, without WAL (file format set to "legacy" 1/1), read-only.
fn open_memory(bytes: &mut [u8]) -> Option<Connection> {
    if bytes.len() < 100 || !bytes.starts_with(b"SQLite format 3\0") {
        return None;
    }
    bytes[18] = 1;
    bytes[19] = 1;
    let mut conn = Connection::open_with_flags(
        ":memory:",
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let len = bytes.len();
    conn.deserialize_read_exact("main", &bytes[..], len, true)
        .ok()?;
    let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;");
    super::sqlite::register_helpers(&conn).ok()?;
    super::sqlite::watch(&conn, len as u64);
    Some(conn)
}

/// Opens exactly one state (`main` or `wal<n>` from the `source_ref`) – for the source panel, which
/// would otherwise have to re-read all states.
pub fn open_state(main: &[u8], wal: &[u8], state: &str) -> Option<Connection> {
    if state == super::sqlite_carve::STATE {
        return super::sqlite_carve::open_carved(&current_image(main, wal));
    }
    let mut bytes = if state == "main" {
        main.to_vec()
    } else {
        let n: usize = state.strip_prefix("wal")?.parse().ok()?;
        let w = crate::wal::parse(wal)?;
        let ps = w.page_size;
        let last = w
            .frames
            .iter()
            .enumerate()
            .filter(|(_, f)| f.commit_pages > 0)
            .map(|(i, _)| i)
            .nth(n.checked_sub(1)?)?;
        let mut img = main.to_vec();
        if !apply_frames(
            &mut img,
            wal,
            &w.frames[..=last],
            ps,
            max_image(main, wal, ps),
        ) {
            return None;
        }
        img
    };
    open_memory(&mut bytes)
}

/// State and original `source_ref` of a recovered row.
pub fn parse_ref(source_ref: &str) -> Option<(&str, &str)> {
    source_ref.strip_prefix(PREFIX)?.split_once(':')
}

#[cfg(test)]
mod tests {
    #[test]
    fn empty_carved_rows_are_not_records() {
        use crate::value::Value;
        let mut m = indexmap::IndexMap::new();
        m.insert("a".to_string(), Value::Null);
        m.insert("b".to_string(), Value::Text(String::new()));
        assert!(super::all_empty(&Value::Map(m.clone())));
        m.insert("c".to_string(), Value::Int(0));
        assert!(!super::all_empty(&Value::Map(m)));
    }

    use super::*;
    use crate::value::Value;

    #[test]
    fn reconstructed_states_have_the_helper_functions() {
        let d = tempfile::tempdir().expect("tmp");
        let (main, wal) = db_with_wal(d.path());
        for state in ["main", "wal1"] {
            let c = open_state(&main, &wal, state).expect("state");
            let (a, b): (Option<String>, Option<i64>) = c
                .query_row(
                    "SELECT typedstream_text(x'00'), be_int(x'0102', 1, 2)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .expect("helpers registered");
            assert_eq!((a, b), (None, Some(0x0102)), "{state}");
        }
    }

    /// Builds a DB in WAL mode, changes it in several commits and returns main file + WAL,
    /// without checkpoint (as on a device).
    fn db_with_wal(dir: &std::path::Path) -> (Vec<u8>, Vec<u8>) {
        let p = dir.join("w.sqlite");
        let c = Connection::open(&p).expect("open");
        c.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO t VALUES (1, 'bleibt'), (2, 'früh gelöscht'), (3, 'spät gelöscht');",
        )
        .expect("init");
        c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("cp");
        // From here on only WAL: the main file contains 1, 2, 3.
        c.execute_batch("DELETE FROM t WHERE id = 2;").expect("d2");
        c.execute_batch("INSERT INTO t VALUES (4, 'neu und wieder weg');")
            .expect("i4");
        c.execute_batch("UPDATE t SET body = 'geändert' WHERE id = 1;")
            .expect("u1");
        c.execute_batch("DELETE FROM t WHERE id IN (3, 4);")
            .expect("d34");
        let main = std::fs::read(&p).expect("main");
        let wal = std::fs::read(dir.join("w.sqlite-wal")).expect("wal");
        drop(c);
        (main, wal)
    }

    #[test]
    fn finds_rows_deleted_in_wal() {
        let dir = tempfile::tempdir().expect("dir");
        let (main, wal) = db_with_wal(dir.path());
        assert!(wal.len() > 32);
        let mut current = Current::default();
        for (id, body) in [(1, "geändert"), (7, "noch da")] {
            current.add(&Row {
                source_ref: format!("rowid:{id}"),
                node: Value::Map(indexmap::IndexMap::from([
                    ("id".to_string(), Value::Int(id)),
                    ("body".to_string(), Value::Text(body.into())),
                ])),
                key: None,
                index: None,
            });
        }
        let mut out: Vec<(String, Value)> = Vec::new();
        let n = recover(&main, &wal, "SELECT id, body FROM t", &current, &mut |r| {
            out.push((r.source_ref.clone(), r.node.clone()));
            Ok(())
        })
        .expect("recover");
        // Deleted rows 2, 3, 4 and the earlier version of the changed row 1.
        assert_eq!(n, 4, "{out:?}");
        let body = |sr: &str| {
            out.iter()
                .find(|(s, _)| s.ends_with(sr))
                .and_then(|(_, v)| match v {
                    Value::Map(m) => m.get("body").cloned(),
                    _ => None,
                })
        };
        assert_eq!(body(":rowid:2"), Some(Value::Text("früh gelöscht".into())));
        assert_eq!(body(":rowid:3"), Some(Value::Text("spät gelöscht".into())));
        assert_eq!(
            body(":rowid:4"),
            Some(Value::Text("neu und wieder weg".into()))
        );
        // rowid 1 still exists, but changed: its earlier content is a recovered record of its
        // own, from the most recent state that held it (before the update in commit 3).
        let r1: Vec<_> = out
            .iter()
            .filter(|(s, _)| s.ends_with(":rowid:1"))
            .collect();
        assert_eq!(r1.len(), 1, "{out:?}");
        assert_eq!(parse_ref(&r1[0].0), Some(("wal2", "rowid:1")));
        assert_eq!(body(":rowid:1"), Some(Value::Text("bleibt".into())));
        // The most recent earlier version wins: rowid 3 comes from a WAL state, not from `main`.
        let r3 = out
            .iter()
            .find(|(s, _)| s.ends_with(":rowid:3"))
            .expect("r3");
        assert!(r3.0.starts_with("recovered:wal"), "{}", r3.0);
        let r2 = out
            .iter()
            .find(|(s, _)| s.ends_with(":rowid:2"))
            .expect("r2");
        assert_eq!(parse_ref(&r2.0), Some(("main", "rowid:2")));
    }

    /// Edits, WAL-only rows and the notes on the history's limits (ADR 0088).
    #[test]
    fn edited_rows_wal_only_rows_and_limit_notes() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("e.sqlite");
        let c = Connection::open(&p).expect("open");
        c.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO t VALUES (1, 'first'), (2, 'untouched');",
        )
        .expect("init");
        c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("cp");
        c.execute_batch("UPDATE t SET body = 'second' WHERE id = 1;")
            .expect("u1");
        c.execute_batch("UPDATE t SET body = 'third' WHERE id = 1;")
            .expect("u2");
        c.execute_batch("INSERT INTO t VALUES (3, 'only in the wal');")
            .expect("i3");
        let main = std::fs::read(&p).expect("main");
        let wal = std::fs::read(dir.path().join("e.sqlite-wal")).expect("wal");
        drop(c);
        let mut current = Current::default();
        for (id, body) in [(1, "third"), (2, "untouched"), (3, "only in the wal")] {
            current.add(&Row {
                source_ref: format!("rowid:{id}"),
                node: Value::Map(indexmap::IndexMap::from([
                    ("id".to_string(), Value::Int(id)),
                    ("body".to_string(), Value::Text(body.into())),
                ])),
                key: None,
                index: None,
            });
        }
        let mut out: Vec<(String, Value)> = Vec::new();
        let h = recover_with(
            &main,
            &wal,
            "SELECT id, body FROM t",
            &crate::extract::sqlite::Provenance::default(),
            &current,
            &|_| {},
            &mut |r| {
                out.push((r.source_ref, r.node));
                Ok(())
            },
        )
        .expect("recover");
        // Both earlier versions of row 1, most recent first; row 2 is unchanged.
        let refs: Vec<&str> = out.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(refs, ["recovered:wal1:rowid:1", "recovered:main:rowid:1"]);
        assert_eq!(h.found, 2);
        // Current rows 1 (changed) and 3 (new) and the version "second" exist only in the WAL.
        assert_eq!(
            h.wal_only,
            ["rowid:1", "rowid:3", "recovered:wal1:rowid:1"],
            "{h:?}"
        );
        assert!(h.notes.is_empty(), "{h:?}");

        // A frame of another WAL generation behind the valid ones is reported, not dropped.
        let ps = crate::wal::parse(&wal).expect("wal").page_size;
        let mut old = wal.clone();
        let mut frame =
            wal[crate::wal::HEADER..crate::wal::HEADER + crate::wal::FRAME_HEADER + ps].to_vec();
        frame[8] ^= 0xff;
        old.extend(&frame);
        let h = recover_with(
            &main,
            &old,
            "SELECT id, body FROM t",
            &crate::extract::sqlite::Provenance::default(),
            &current,
            &|_| {},
            &mut |_| Ok(()),
        )
        .expect("recover");
        assert_eq!(h.found, 2);
        assert!(
            h.notes.iter().any(|n| n.contains("older WAL generation")),
            "{:?}",
            h.notes
        );
    }

    #[test]
    fn single_state_matches_recovered_row() {
        let dir = tempfile::tempdir().expect("dir");
        let (main, wal) = db_with_wal(dir.path());
        let mut out: Vec<(String, Value)> = Vec::new();
        recover(
            &main,
            &wal,
            "SELECT id, body FROM t",
            &Current::default(),
            &mut |r| {
                out.push((r.source_ref.clone(), r.node.clone()));
                Ok(())
            },
        )
        .expect("recover");
        for (sr, _) in out
            .iter()
            .filter(|(s, _)| s.ends_with(":rowid:3") || s.ends_with(":rowid:2"))
        {
            let (state, inner) = parse_ref(sr).expect("ref");
            let rowid: i64 = inner
                .strip_prefix("rowid:")
                .and_then(|s| s.parse().ok())
                .expect("rowid");
            let conn = open_state(&main, &wal, state).expect("state");
            let body: String = conn
                .query_row("SELECT body FROM t WHERE rowid = ?1", [rowid], |r| r.get(0))
                .expect("row");
            assert!(body.contains("gelöscht"), "{sr}: {body}");
        }
        assert!(open_state(&main, &wal, "wal99").is_none());
    }

    /// A WAL with a valid checksum chain from (page number, DB size after commit, page).
    fn wal_of(ps: usize, frames: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
        let mut w = Vec::new();
        for v in [0x377f_0682u32, 3_007_000, ps as u32, 0, 11, 22] {
            w.extend(v.to_be_bytes());
        }
        let mut s = crate::wal::checksum(false, &w, (0, 0));
        w.extend(s.0.to_be_bytes());
        w.extend(s.1.to_be_bytes());
        for (pgno, commit, page) in frames {
            let mut head = Vec::new();
            head.extend(pgno.to_be_bytes());
            head.extend(commit.to_be_bytes());
            s = crate::wal::checksum(false, page, crate::wal::checksum(false, &head, s));
            w.extend(&head);
            w.extend(11u32.to_be_bytes());
            w.extend(22u32.to_be_bytes());
            w.extend(s.0.to_be_bytes());
            w.extend(s.1.to_be_bytes());
            w.extend(page);
        }
        w
    }

    #[test]
    fn invented_page_numbers_do_not_allocate_or_panic() {
        let dir = tempfile::tempdir().expect("dir");
        let (main, _) = db_with_wal(dir.path());
        let ps = 4096usize;
        let page1 = main[..ps].to_vec();
        for bad in [0u32, u32::MAX, 1 << 30] {
            // Commit 1 is valid, commit 2 names a page that cannot exist (previously:
            // underflow or `resize` to up to 16 TiB), commit 3 is the current state.
            let wal = wal_of(
                ps,
                &[
                    (1, (main.len() / ps) as u32, page1.clone()),
                    (bad, (main.len() / ps) as u32, page1.clone()),
                    (1, (main.len() / ps) as u32, page1.clone()),
                ],
            );
            assert_eq!(crate::wal::parse(&wal).expect("wal").frames.len(), 3);
            let mut out = Vec::new();
            recover(
                &main,
                &wal,
                "SELECT id, body FROM t",
                &Current::default(),
                &mut |r| {
                    out.push(r.source_ref);
                    Ok(())
                },
            )
            .expect("recover");
            // Main file and commit 1 stay readable: the three rows of the main file.
            assert_eq!(out.len(), 3, "{bad}: {out:?}");
            assert!(open_state(&main, &wal, "wal1").is_some());
            assert!(open_state(&main, &wal, "wal2").is_none());
        }
    }

    #[test]
    fn carved_rows_without_wal() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("c.sqlite");
        let c = Connection::open(&p).expect("open");
        c.execute_batch(
            "PRAGMA secure_delete = OFF;
             CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);",
        )
        .expect("init");
        for i in 1..=50 {
            c.execute(
                "INSERT INTO t VALUES (?1, ?2)",
                rusqlite::params![i, format!("Zeile {i}")],
            )
            .expect("ins");
        }
        c.execute_batch("DELETE FROM t WHERE id = 50;")
            .expect("del");
        drop(c);
        let main = std::fs::read(&p).expect("read");
        let mut current = Current::default();
        for i in 1..50 {
            current.add(&Row {
                source_ref: format!("rowid:{i}"),
                node: Value::Map(indexmap::IndexMap::from([
                    ("id".to_string(), Value::Int(i)),
                    ("body".to_string(), Value::Text(format!("Zeile {i}"))),
                ])),
                key: None,
                index: None,
            });
        }
        let img = current_image(&main, b"");
        let mut out = Vec::new();
        let n = recover_carved(
            &img,
            "SELECT id, body FROM t",
            &current,
            &Current::default(),
            &mut |r| {
                out.push((r.source_ref.clone(), r.node.clone()));
                Ok(())
            },
        )
        .expect("carve");
        assert_eq!(n, 1, "{out:?}");
        assert_eq!(out[0].0, "recovered:carved:rowid:50");
        assert_eq!(parse_ref(&out[0].0), Some(("carved", "rowid:50")));
        let conn = open_state(&main, b"", "carved").expect("state");
        let body: String = conn
            .query_row("SELECT body FROM t WHERE rowid = 50", [], |r| r.get(0))
            .expect("row");
        assert_eq!(body, "Zeile 50");
    }

    /// The current state from main file and WAL matches what SQLite reads after the checkpoint;
    /// without WAL the main file is not copied.
    #[test]
    fn current_image_applies_all_commits_without_copying_per_commit() {
        let dir = tempfile::tempdir().expect("dir");
        let (main, wal) = db_with_wal(dir.path());
        assert!(matches!(
            current_image(&main, b""),
            std::borrow::Cow::Borrowed(_)
        ));
        let mut img = current_image(&main, &wal).into_owned();
        let conn = open_memory(&mut img).expect("open");
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT id, body FROM t ORDER BY id")
            .expect("prep")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("q")
            .flatten()
            .collect();
        assert_eq!(rows, vec![(1, "geändert".to_string())]);
        // A commit with an invented page number does not count; the commits before it do.
        let ps = 4096usize;
        let page1 = main[..ps].to_vec();
        let n = (main.len() / ps) as u32;
        let bad = wal_of(ps, &[(1, n, page1.clone()), (u32::MAX, n, page1.clone())]);
        assert_eq!(current_image(&main, &bad).len(), main.len());
    }

    /// Many commits: every deleted row comes exactly once, from its most recent state, and the
    /// states are named the way [`open_state`] rebuilds them.
    #[test]
    fn many_commits_report_the_latest_version_once() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("m.sqlite");
        let c = Connection::open(&p).expect("open");
        c.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO t VALUES (1, 'v0');",
        )
        .expect("init");
        c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("cp");
        for i in 1..=20 {
            c.execute("UPDATE t SET body = ?1 WHERE id = 1", [format!("v{i}")])
                .expect("upd");
            c.execute(
                "INSERT INTO t VALUES (?1, ?2)",
                rusqlite::params![100 + i, format!("neu {i}")],
            )
            .expect("ins");
        }
        c.execute_batch("DELETE FROM t;").expect("del");
        let main = std::fs::read(&p).expect("main");
        let wal = std::fs::read(dir.path().join("m.sqlite-wal")).expect("wal");
        drop(c);
        let mut out: Vec<(String, Value)> = Vec::new();
        let n = recover(
            &main,
            &wal,
            "SELECT id, body FROM t",
            &Current::default(),
            &mut |r| {
                out.push((r.source_ref, r.node));
                Ok(())
            },
        )
        .expect("recover");
        assert_eq!(n, 21, "{out:?}");
        let refs: HashSet<&str> = out
            .iter()
            .filter_map(|(s, _)| parse_ref(s).map(|(_, inner)| inner))
            .collect();
        assert_eq!(refs.len(), 21);
        // Row 1: last version before deletion, from the most recent earlier state.
        let (sr, node) = out
            .iter()
            .find(|(s, _)| s.ends_with(":rowid:1"))
            .expect("row 1");
        assert!(matches!(node, Value::Map(m) if m.get("body") == Some(&Value::Text("v20".into()))));
        let (state, _) = parse_ref(sr).expect("ref");
        let conn = open_state(&main, &wal, state).expect("state");
        let body: String = conn
            .query_row("SELECT body FROM t WHERE id = 1", [], |r| r.get(0))
            .expect("row");
        assert_eq!(body, "v20");
        // Most recent state first.
        let states: Vec<usize> = out
            .iter()
            .filter_map(|(s, _)| parse_ref(s)?.0.strip_prefix("wal")?.parse().ok())
            .collect();
        assert!(states.windows(2).all(|w| w[0] >= w[1]), "{states:?}");
    }

    #[test]
    fn content_hash_tells_values_apart() {
        let row = |v: Value| Value::Map(indexmap::IndexMap::from([("a".to_string(), v)]));
        let h = |v: Value| content_hash(&row(v));
        assert_eq!(h(Value::Text("x".into())), h(Value::Text("x".into())));
        assert_ne!(h(Value::Text("x".into())), h(Value::Bytes(b"x".to_vec())));
        assert_ne!(h(Value::Int(1)), h(Value::Float(1.0)));
        assert_ne!(h(Value::Null), h(Value::Int(0)));
        assert_ne!(
            h(Value::Bytes(vec![1, 2])),
            h(Value::List(vec![Value::Int(1), Value::Int(2)]))
        );
    }

    #[test]
    fn no_wal_no_history() {
        let mut n = 0;
        assert_eq!(
            recover(b"", b"", "SELECT 1", &Current::default(), &mut |_| {
                n += 1;
                Ok(())
            })
            .expect("ok"),
            0
        );
        assert_eq!(n, 0);
    }

    /// A query without rowid (WITH) matches earlier states by its key field: the rows deleted
    /// in the WAL come back as `recovered:<state>:key:<value>`, the earlier version of a changed
    /// row too, and only the rows missing in the current state.
    #[test]
    fn rows_without_rowid_are_recovered_by_key() {
        let dir = tempfile::tempdir().expect("dir");
        let (main, wal) = db_with_wal(dir.path());
        let q = "WITH x AS (SELECT id, body FROM t) SELECT id, body FROM x";
        let prov = crate::extract::sqlite::Provenance::keyed(Some("id"));
        let mut current = Current::default();
        current.add(&Row {
            source_ref: "key:1".into(),
            node: Value::Map(indexmap::IndexMap::from([
                ("id".to_string(), Value::Int(1)),
                ("body".to_string(), Value::Text("geändert".into())),
            ])),
            key: None,
            index: None,
        });
        let mut out: Vec<String> = Vec::new();
        let h = recover_with(&main, &wal, q, &prov, &current, &|_| {}, &mut |r| {
            out.push(r.source_ref);
            Ok(())
        })
        .expect("recover");
        out.sort();
        assert_eq!(
            out,
            [
                "recovered:main:key:2",
                "recovered:wal2:key:1",
                "recovered:wal3:key:3",
                "recovered:wal3:key:4"
            ]
        );
        assert!(h.wal_only.contains(&"key:1".to_string()), "{h:?}");
        // Without a key the same query has no history.
        let n = recover(&main, &wal, q, &Current::default(), &mut |_| Ok(())).expect("r");
        assert_eq!(n, 0);
    }
}
