//! Full-text folding for German and Swiss spellings (opt-in FTS5 tokenizer `flown6_fold`).
//!
//! `Grüße`, `Grüsse` and `Gruesse` are the same word written three ways: with ß, the Swiss
//! spelling with ss, and the transliteration without umlauts. The default tokenizer of the
//! full-text index (`unicode61`, diacritics removed) keeps them apart: `gruße`, `grusse` and
//! `gruesse` are three different tokens.
//!
//! `flown6_fold` wraps `unicode61` (same word boundaries, same lower-casing, same diacritic
//! removal, same options) and changes two things, identically on the document and the query
//! side:
//!
//! - `ß` (and capital `ẞ`) becomes `ss` in every token: `Grüße` → `grusse`.
//! - A word with an umlaut (`ä ö ü`, precomposed or as a combining diaeresis) gets a second token
//!   at the same position (`FTS5_TOKEN_COLOCATED`) with the umlaut written out:
//!   `Grüße` → `grusse` + `gruesse`.
//!
//! A query word matches a document word when one of its forms equals one of the document word's
//! forms. So `Grüße`, `Grüsse` and `Gruesse` find each other, and `Grusse` (umlaut left out, as
//! before) still finds `Grüße`/`Grüsse`. Prefix search and phrases work on both forms.
//!
//! The tokenizer is registered on every SQLite connection of the process ([`register`] as an
//! automatic extension, [`install`] on a connection opened before). An index is created with it
//! only on request (`tokenize='flown6_fold'`, [`FTS_TOKENIZE`]); an index without it keeps the
//! previous behaviour. Other SQLite programs cannot read a folding index (unknown tokenizer);
//! the rest of the case file stays readable for them.

use rusqlite::Connection;
use rusqlite::ffi;
use std::borrow::Cow;
use std::ffi::{c_char, c_int, c_void};
use std::ptr::null_mut;

/// Name of the tokenizer.
pub const TOKENIZER: &str = "flown6_fold";
const TOKENIZER_C: &std::ffi::CStr = c"flown6_fold";
/// FTS5 option of a folding full-text table.
pub const FTS_TOKENIZE: &str = "tokenize='flown6_fold'";

/// Does the `CREATE VIRTUAL TABLE` statement `sql` create a folding full-text table?
pub fn is_folding_sql(sql: &str) -> bool {
    sql.contains(TOKENIZER)
}

/// Does the full-text table `table` in `schema` of `conn` fold? `false` if it does not exist.
/// Reads only the schema: works without the tokenizer, e.g. in another program.
pub fn table_folds(conn: &Connection, schema: &str, table: &str) -> bool {
    conn.query_row(
        &format!("SELECT sql FROM {schema}.sqlite_master WHERE type = 'table' AND name = ?1"),
        [table],
        |r| r.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
    .is_some_and(|s| is_folding_sql(&s))
}

/// Does the full-text index the viewer searches on `conn` fold? The case file's own
/// `artifacts_fts`, or the one in the attached search file of a case index (ADR 0083).
pub fn search_folds(conn: &Connection) -> bool {
    let attached = conn
        .query_row(
            "SELECT 1 FROM pragma_database_list WHERE name = 'search_fts'",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if attached && table_folds(conn, "search_fts", "artifacts_fts") {
        return true;
    }
    table_folds(conn, "main", "artifacts_fts")
}

/// Registers the tokenizer for every SQLite connection the process opens from now on (once
/// per process; cheap to call again).
pub fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: `auto_ext` opens no database and does not touch the list of automatic
        // extensions.
        let _ = unsafe { rusqlite::auto_extension::register_auto_extension(auto_ext) };
    });
}

/// Registers the tokenizer on one connection (a connection opened before [`register`]).
/// Does nothing if it is there already.
pub fn install(conn: &Connection) -> rusqlite::Result<()> {
    // SAFETY: the handle is valid for the life of `conn`; nothing is closed here.
    let rc = unsafe { install_raw(conn.handle()) };
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(rusqlite::Error::SqliteFailure(
            ffi::Error::new(rc),
            Some("full-text tokenizer flown6_fold not registered".into()),
        ))
    }
}

unsafe extern "C" fn auto_ext(
    db: *mut ffi::sqlite3,
    _err: *mut *mut c_char,
    _api: *const ffi::sqlite3_api_routines,
) -> c_int {
    // Getting the FTS5 API runs a statement, and every statement reads the schema first. A file
    // whose schema cannot be read now (damaged, truncated, locked) must still open: SQLite's
    // `sqlite3_open` fails if an automatic extension leaves an error code behind, and a rescue
    // reads such a file with `writable_schema` set later. So the error is cleared (an empty
    // `sqlite3_exec` resets it) and [`install`] is tried again on the connection later
    // (`crate::untrusted_schema`, the rescue's tolerant open).
    unsafe {
        if install_raw(db) != ffi::SQLITE_OK {
            ffi::sqlite3_exec(db, c"".as_ptr(), None, null_mut(), null_mut());
        }
    }
    ffi::SQLITE_OK
}

/// The FTS5 API of a connection (`SELECT fts5(?1)` with a pointer binding).
unsafe fn fts5_api(db: *mut ffi::sqlite3) -> *mut ffi::fts5_api {
    unsafe {
        let mut stmt: *mut ffi::sqlite3_stmt = null_mut();
        if ffi::sqlite3_prepare_v2(db, c"SELECT fts5(?1)".as_ptr(), -1, &mut stmt, null_mut())
            != ffi::SQLITE_OK
        {
            return null_mut();
        }
        let mut api: *mut ffi::fts5_api = null_mut();
        ffi::sqlite3_bind_pointer(
            stmt,
            1,
            (&mut api as *mut *mut ffi::fts5_api).cast(),
            c"fts5_api_ptr".as_ptr(),
            None,
        );
        ffi::sqlite3_step(stmt);
        ffi::sqlite3_finalize(stmt);
        if api.is_null() || (*api).iVersion < 2 {
            null_mut()
        } else {
            api
        }
    }
}

unsafe fn install_raw(db: *mut ffi::sqlite3) -> c_int {
    unsafe {
        let api = fts5_api(db);
        if api.is_null() {
            return ffi::SQLITE_ERROR;
        }
        let (Some(find), Some(create)) = ((*api).xFindTokenizer, (*api).xCreateTokenizer) else {
            return ffi::SQLITE_ERROR;
        };
        let mut ud: *mut c_void = null_mut();
        let mut existing: ffi::fts5_tokenizer = std::mem::zeroed();
        if find(api, TOKENIZER_C.as_ptr(), &mut ud, &mut existing) == ffi::SQLITE_OK {
            return ffi::SQLITE_OK;
        }
        let mut t = ffi::fts5_tokenizer {
            xCreate: Some(x_create),
            xDelete: Some(x_delete),
            xTokenize: Some(x_tokenize),
        };
        // The API pointer lives as long as the connection, like the tokenizer.
        create(api, TOKENIZER_C.as_ptr(), api.cast(), &mut t, None)
    }
}

/// One instance: two `unicode61` tokenizers with the same options, one for the text and one
/// for the written-out umlaut form of a word (called from inside the first one's callback; an
/// instance must not be re-entered).
struct Fold {
    uni: ffi::fts5_tokenizer,
    main: *mut ffi::Fts5Tokenizer,
    aux: *mut ffi::Fts5Tokenizer,
}

unsafe extern "C" fn x_create(
    ud: *mut c_void,
    az_arg: *mut *const c_char,
    n_arg: c_int,
    pp_out: *mut *mut ffi::Fts5Tokenizer,
) -> c_int {
    unsafe {
        let api = ud as *mut ffi::fts5_api;
        let Some(find) = (*api).xFindTokenizer else {
            return ffi::SQLITE_ERROR;
        };
        let mut uud: *mut c_void = null_mut();
        let mut uni: ffi::fts5_tokenizer = std::mem::zeroed();
        let rc = find(api, c"unicode61".as_ptr(), &mut uud, &mut uni);
        if rc != ffi::SQLITE_OK {
            return rc;
        }
        let (Some(create), Some(delete)) = (uni.xCreate, uni.xDelete) else {
            return ffi::SQLITE_ERROR;
        };
        let mut main: *mut ffi::Fts5Tokenizer = null_mut();
        let rc = create(uud, az_arg, n_arg, &mut main);
        if rc != ffi::SQLITE_OK {
            return rc;
        }
        let mut aux: *mut ffi::Fts5Tokenizer = null_mut();
        let rc = create(uud, az_arg, n_arg, &mut aux);
        if rc != ffi::SQLITE_OK {
            delete(main);
            return rc;
        }
        *pp_out = Box::into_raw(Box::new(Fold { uni, main, aux })).cast();
        ffi::SQLITE_OK
    }
}

unsafe extern "C" fn x_delete(p: *mut ffi::Fts5Tokenizer) {
    if p.is_null() {
        return;
    }
    unsafe {
        let f = Box::from_raw(p.cast::<Fold>());
        if let Some(delete) = f.uni.xDelete {
            delete(f.main);
            delete(f.aux);
        }
    }
}

type TokenFn =
    unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, c_int, c_int) -> c_int;

/// State of one `xTokenize` call, handed to the callback of the inner tokenizer.
struct Run<'a> {
    fold: &'a Fold,
    ctx: *mut c_void,
    x_token: TokenFn,
    flags: c_int,
    text: &'a [u8],
}

unsafe extern "C" fn x_tokenize(
    p: *mut ffi::Fts5Tokenizer,
    ctx: *mut c_void,
    flags: c_int,
    text: *const c_char,
    n_text: c_int,
    x_token: Option<TokenFn>,
) -> c_int {
    unsafe {
        let (Some(x_token), Some(tokenize)) = (x_token, (*p.cast::<Fold>()).uni.xTokenize) else {
            return ffi::SQLITE_ERROR;
        };
        let fold = &*p.cast::<Fold>();
        let bytes = if text.is_null() || n_text <= 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(text.cast::<u8>(), n_text as usize)
        };
        let mut run = Run {
            fold,
            ctx,
            x_token,
            flags,
            text: bytes,
        };
        tokenize(
            fold.main,
            (&mut run as *mut Run).cast(),
            flags,
            text,
            n_text,
            Some(on_token),
        )
    }
}

/// Callback of the inner `unicode61`: hands on the token with ß → ss and, for a word with an
/// umlaut, the written-out form at the same position.
unsafe extern "C" fn on_token(
    p: *mut c_void,
    tflags: c_int,
    token: *const c_char,
    n_token: c_int,
    start: c_int,
    end: c_int,
) -> c_int {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let run = &*p.cast::<Run>();
        let tok = if token.is_null() || n_token <= 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(token.cast::<u8>(), n_token as usize)
        };
        let primary = sharp_s(tok);
        let rc = emit(run, tflags, &primary, start, end);
        if rc != ffi::SQLITE_OK {
            return rc;
        }
        let original = run
            .text
            .get(start.max(0) as usize..end.max(0) as usize)
            .and_then(|b| std::str::from_utf8(b).ok());
        let Some(written) = original.and_then(write_out_umlauts) else {
            return ffi::SQLITE_OK;
        };
        let Some(second) = inner_token(run, &written) else {
            return ffi::SQLITE_OK;
        };
        let second = sharp_s(&second);
        if second.as_ref() == primary.as_ref() {
            return ffi::SQLITE_OK;
        }
        emit(run, tflags | ffi::FTS5_TOKEN_COLOCATED, &second, start, end)
    }));
    r.unwrap_or(ffi::SQLITE_ERROR)
}

unsafe fn emit(run: &Run, tflags: c_int, tok: &[u8], start: c_int, end: c_int) -> c_int {
    unsafe {
        (run.x_token)(
            run.ctx,
            tflags,
            tok.as_ptr().cast(),
            tok.len() as c_int,
            start,
            end,
        )
    }
}

/// The single token `unicode61` makes of `word` (lower-cased, diacritics removed); `None` if
/// it makes none or several.
unsafe fn inner_token(run: &Run, word: &str) -> Option<Vec<u8>> {
    unsafe extern "C" fn collect(
        p: *mut c_void,
        _tflags: c_int,
        token: *const c_char,
        n_token: c_int,
        _start: c_int,
        _end: c_int,
    ) -> c_int {
        unsafe {
            let out = &mut *p.cast::<(usize, Vec<u8>)>();
            out.0 += 1;
            if out.0 == 1 && !token.is_null() && n_token > 0 {
                out.1 = std::slice::from_raw_parts(token.cast::<u8>(), n_token as usize).to_vec();
            }
        }
        ffi::SQLITE_OK
    }
    let tokenize = run.fold.uni.xTokenize?;
    let mut out: (usize, Vec<u8>) = (0, vec![]);
    let rc = unsafe {
        tokenize(
            run.fold.aux,
            (&mut out as *mut (usize, Vec<u8>)).cast(),
            run.flags,
            word.as_ptr().cast(),
            word.len() as c_int,
            Some(collect),
        )
    };
    (rc == ffi::SQLITE_OK && out.0 == 1 && !out.1.is_empty()).then_some(out.1)
}

/// `ß` (and `ẞ`, which `unicode61` lower-cases to `ß`) → `ss` in a lower-cased token.
pub fn sharp_s(tok: &[u8]) -> Cow<'_, [u8]> {
    const SS: [u8; 2] = [0xC3, 0x9F];
    const CAP: [u8; 3] = [0xE1, 0xBA, 0x9E];
    if !tok.windows(2).any(|w| w == SS) && !tok.windows(3).any(|w| w == CAP) {
        return Cow::Borrowed(tok);
    }
    let mut out = Vec::with_capacity(tok.len() + 2);
    let mut i = 0;
    while i < tok.len() {
        if tok[i..].starts_with(&SS) {
            out.extend_from_slice(b"ss");
            i += 2;
        } else if tok[i..].starts_with(&CAP) {
            out.extend_from_slice(b"ss");
            i += 3;
        } else {
            out.push(tok[i]);
            i += 1;
        }
    }
    Cow::Owned(out)
}

/// The word with its umlauts written out (`ä` → `ae`, `ö` → `oe`, `ü` → `ue`, also for a
/// combining diaeresis after a, o, u); `None` if it has none.
pub fn write_out_umlauts(word: &str) -> Option<String> {
    if !word
        .chars()
        .any(|c| matches!(c, 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü' | '\u{0308}'))
    {
        return None;
    }
    let mut out = String::with_capacity(word.len() + 4);
    let mut changed = false;
    let mut prev: Option<char> = None;
    for c in word.chars() {
        match c {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'Ä' => out.push_str("AE"),
            'Ö' => out.push_str("OE"),
            'Ü' => out.push_str("UE"),
            '\u{0308}' if matches!(prev, Some('a' | 'o' | 'u' | 'A' | 'O' | 'U')) => {
                out.push('e');
            }
            _ => {
                out.push(c);
                prev = Some(c);
                continue;
            }
        }
        changed = true;
        prev = None;
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().expect("sqlite");
        install(&c).expect("sqlite");
        c
    }

    fn terms(c: &Connection, text: &str) -> Vec<String> {
        c.execute_batch(
            "DROP TABLE IF EXISTS t; DROP TABLE IF EXISTS v; \
             CREATE VIRTUAL TABLE t USING fts5(x, tokenize='flown6_fold'); \
             CREATE VIRTUAL TABLE v USING fts5vocab(t, 'row');",
        )
        .expect("sqlite");
        c.execute("INSERT INTO t(x) VALUES (?1)", [text])
            .expect("sqlite");
        let mut st = c
            .prepare("SELECT term FROM v ORDER BY term")
            .expect("sqlite");
        st.query_map([], |r| r.get(0))
            .expect("sqlite")
            .collect::<rusqlite::Result<_>>()
            .expect("sqlite")
    }

    #[test]
    fn helpers() {
        assert_eq!(sharp_s("straße".as_bytes()).as_ref(), b"strasse");
        assert_eq!(sharp_s("\u{1E9E}".as_bytes()).as_ref(), b"ss");
        assert!(matches!(sharp_s(b"plain"), Cow::Borrowed(_)));
        assert_eq!(write_out_umlauts("Grüße").as_deref(), Some("Grueße"));
        assert_eq!(write_out_umlauts("ÄRGER").as_deref(), Some("AERGER"));
        assert_eq!(
            write_out_umlauts("Gru\u{0308}sse").as_deref(),
            Some("Gruesse")
        );
        assert_eq!(write_out_umlauts("Gruss"), None);
        assert_eq!(write_out_umlauts("café"), None);
    }

    #[test]
    fn document_tokens() {
        let c = conn();
        assert_eq!(terms(&c, "Grüße"), ["gruesse", "grusse"]);
        assert_eq!(terms(&c, "GRÜSSE"), ["gruesse", "grusse"]);
        assert_eq!(terms(&c, "Gruesse"), ["gruesse"]);
        assert_eq!(terms(&c, "Straße STRASSE"), ["strasse"]);
        // Decomposed umlaut (file names from macOS).
        assert_eq!(terms(&c, "Gru\u{0308}ße"), ["gruesse", "grusse"]);
        // Other diacritics are removed as before; other scripts unchanged.
        assert_eq!(terms(&c, "Café naïve"), ["cafe", "naive"]);
        assert_eq!(terms(&c, "Москва 東京"), ["москва", "東京"]);
    }

    fn hits(c: &Connection, q: &str) -> Vec<i64> {
        let mut st = c
            .prepare("SELECT rowid FROM t WHERE t MATCH ?1 ORDER BY rowid")
            .expect("sqlite");
        st.query_map([q], |r| r.get(0))
            .expect("sqlite")
            .collect::<rusqlite::Result<_>>()
            .expect("sqlite")
    }

    #[test]
    fn spellings_find_each_other() {
        let c = conn();
        c.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(x, content='', tokenize='flown6_fold'); \
             INSERT INTO t(rowid, x) VALUES (1, 'Schöne Grüße vom Hafen'), \
               (2, 'Liebe Grüsse aus Zürich'), (3, 'Viele Gruesse, Muenchen'), \
               (4, 'Grusse ohne Umlaut'), (5, 'Gross und klein'), (6, 'Größe 42');",
        )
        .expect("sqlite");
        for q in ["\"Grüße\"*", "\"Grüsse\"*", "\"gruesse\"*", "\"GRÜSSE\""] {
            let h = hits(&c, q);
            assert!([1, 2, 3].iter().all(|i| h.contains(i)), "{q}: {h:?}");
        }
        // Without the umlaut (as unicode61 always allowed): ü-words, not the transliteration.
        assert_eq!(hits(&c, "\"Grusse\""), [1, 2, 4]);
        // Gruß has no umlaut: ß and ss find each other, the transliteration of ü is not involved.
        assert_eq!(hits(&c, "gruß*"), [1, 2, 4]);
        // Prefixes of both forms, phrases across words.
        assert_eq!(hits(&c, "\"grü\"*"), [1, 2, 3, 4]);
        assert_eq!(hits(&c, "\"grue\"*"), [1, 2, 3]);
        assert_eq!(hits(&c, "\"schoene gruesse\""), [1]);
        assert_eq!(hits(&c, "\"Zuerich\""), [2]);
        assert_eq!(hits(&c, "\"München\""), [3]);
        assert_eq!(hits(&c, "\"Grösse\""), [6]);
        assert_eq!(hits(&c, "\"Groesse\""), [6]);
        assert_eq!(hits(&c, "\"gross\""), [5]);
    }

    #[test]
    fn detects_folding_tables() {
        let c = conn();
        c.execute_batch(
            "CREATE VIRTUAL TABLE artifacts_fts USING fts5(data, content='', tokenize='flown6_fold');",
        )
        .expect("sqlite");
        assert!(table_folds(&c, "main", "artifacts_fts"));
        assert!(search_folds(&c));
        let plain = Connection::open_in_memory().expect("sqlite");
        plain
            .execute_batch("CREATE VIRTUAL TABLE artifacts_fts USING fts5(data, content='');")
            .expect("sqlite");
        assert!(!search_folds(&plain));
    }

    /// A file whose schema cannot be read when it is opened still opens (the automatic
    /// extension must not fail `sqlite3_open`), and the tokenizer is installed once it can.
    #[test]
    fn unreadable_schema_does_not_fail_the_open() {
        register();
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("t.db");
        {
            let mut c = Connection::open(&p).expect("create");
            c.execute_batch("PRAGMA page_size = 4096; CREATE TABLE a(x); CREATE TABLE b(y);")
                .expect("schema");
            let tx = c.transaction().expect("tx");
            for i in 0..5000 {
                tx.execute(
                    "INSERT INTO a VALUES (?1)",
                    [format!("row {i} {}", "x".repeat(60))],
                )
                .expect("row");
            }
            tx.commit().expect("commit");
        }
        let len = std::fs::metadata(&p).expect("len").len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .and_then(|f| f.set_len(len / 2))
            .expect("truncate");
        let uri = format!("file:{}?immutable=1", p.display());
        let c = Connection::open_with_flags(
            &uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .expect("a truncated file still opens");
        c.execute_batch("PRAGMA writable_schema = ON;")
            .expect("tolerant");
        let n: i64 = c
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))
            .expect("schema readable now");
        assert_eq!(n, 2);
        install(&c).expect("installed once the schema is readable");
    }

    #[test]
    fn registered_for_new_connections() {
        register();
        let c = Connection::open_in_memory().expect("sqlite");
        c.execute_batch("CREATE VIRTUAL TABLE t USING fts5(x, tokenize='flown6_fold');")
            .expect("sqlite");
        // Installing again on the same connection is harmless.
        install(&c).expect("sqlite");
    }
}
