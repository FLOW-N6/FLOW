//! SELECT-only check for `source.query` (security rule 6).
//!
//! A small tokenizer, not a full SQL parser: it removes comments and
//! string literals and then checks that there is exactly one statement, which starts with `SELECT`
//! or `WITH … SELECT` and contains no forbidden keyword. At runtime
//! the engine also checks `sqlite3_stmt_readonly` and opens the DB with `immutable=1`.
//!
//! Function and table names may be quoted in SQLite (`"load_extension"(…)`,
//! `FROM 'pragma_database_list'`); the function lists therefore also apply to quoted names.

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SqlError {
    #[error("query is empty")]
    Empty,
    #[error("query contains more than one statement")]
    Multiple,
    #[error("query must start with SELECT or WITH, not with `{0}`")]
    NotSelect(String),
    #[error("query contains the forbidden keyword `{0}`")]
    Forbidden(String),
    #[error("query calls the non-permitted function `{0}`")]
    ForbiddenFunction(String),
    #[error("query contains an unterminated literal or comment")]
    Unterminated,
}

const FORBIDDEN: &[&str] = &[
    "ATTACH",
    "DETACH",
    "PRAGMA",
    "INSERT",
    "UPDATE",
    "DELETE",
    "REPLACE",
    "UPSERT",
    "CREATE",
    "DROP",
    "ALTER",
    "VACUUM",
    "REINDEX",
    "ANALYZE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE",
    "RETURNING",
    "TRIGGER",
];

/// Table-valued PRAGMA functions that only read.
const PRAGMA_WHITELIST: &[&str] = &[
    "pragma_table_info",
    "pragma_table_xinfo",
    "pragma_index_list",
    "pragma_index_info",
    "pragma_index_xinfo",
    "pragma_foreign_key_list",
];

const FORBIDDEN_FUNCTIONS: &[&str] = &[
    "load_extension",
    "readfile",
    "writefile",
    "edit",
    "fts3_tokenizer",
    "zipfile",
    "sqlar_uncompress",
    "fsdir",
];

/// Checks that `query` is a single SELECT.
pub fn check_select_only(query: &str) -> Result<(), SqlError> {
    let tokens = tokenize(query)?;
    let mut first: Option<&str> = None;
    let mut statements = 0usize;
    let mut pending = false;
    for t in &tokens {
        match t {
            Tok::Semicolon => {
                if pending {
                    statements += 1;
                    pending = false;
                }
            }
            Tok::Word(_) | Tok::Quoted(_) | Tok::Other | Tok::LParen => {
                if statements > 0 {
                    return Err(SqlError::Multiple);
                }
                pending = true;
                if let (Tok::Word(w), None) = (t, first) {
                    first = Some(w);
                }
            }
        }
    }
    let first = first.ok_or(SqlError::Empty)?;
    let upper = first.to_ascii_uppercase();
    if upper != "SELECT" && upper != "WITH" {
        return Err(SqlError::NotSelect(first.to_string()));
    }
    for (i, t) in tokens.iter().enumerate() {
        let is_call = matches!(tokens.get(i + 1), Some(Tok::LParen));
        match t {
            Tok::Word(w) => {
                let u = w.to_ascii_uppercase();
                // `replace(x, y, z)` is a string function, not `REPLACE INTO`.
                if FORBIDDEN.contains(&u.as_str()) && !(u == "REPLACE" && is_call) {
                    return Err(SqlError::Forbidden(u));
                }
                // `edit` is forbidden only as a function call; allowed as a column name.
                check_function(&w.to_ascii_lowercase(), is_call, false)?;
            }
            // Quoted names: as a function only with a call, as a `pragma_…` table always. A
            // literal `'pragma_…'` falls under this too; that is valid SQLite as a table name.
            Tok::Quoted(q) => check_function(&q.to_ascii_lowercase(), is_call, true)?,
            _ => {}
        }
    }
    Ok(())
}

fn check_function(lower: &str, is_call: bool, quoted: bool) -> Result<(), SqlError> {
    if lower.starts_with("pragma_") && !PRAGMA_WHITELIST.contains(&lower) {
        return Err(SqlError::ForbiddenFunction(lower.to_string()));
    }
    if FORBIDDEN_FUNCTIONS.contains(&lower) && (is_call || (lower != "edit" && !quoted)) {
        return Err(SqlError::ForbiddenFunction(lower.to_string()));
    }
    Ok(())
}

#[derive(Debug)]
enum Tok<'a> {
    Word(&'a str),
    /// Content of a literal or quoted identifier, doubled quotes resolved.
    Quoted(String),
    Semicolon,
    LParen,
    Other,
}

fn tokenize(q: &str) -> Result<Vec<Tok<'_>>, SqlError> {
    let b = q.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let end = q[i + 2..].find("*/").ok_or(SqlError::Unterminated)?;
            i = i + 2 + end + 2;
        } else if c == b'\'' || c == b'"' || c == b'`' || c == b'[' {
            // Literals and quoted identifiers do not count as keywords.
            let close = if c == b'[' { b']' } else { c };
            let mut j = i + 1;
            loop {
                if j >= b.len() {
                    return Err(SqlError::Unterminated);
                }
                if b[j] == close {
                    if close != b']' && b.get(j + 1) == Some(&close) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            let inner = &q[i + 1..j];
            out.push(Tok::Quoted(if close == b']' {
                inner.to_string()
            } else {
                let c = char::from(close);
                inner.replace(&format!("{c}{c}"), &c.to_string())
            }));
            i = j + 1;
        } else if c == b';' {
            out.push(Tok::Semicolon);
            i += 1;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            out.push(Tok::Word(&q[start..i]));
        } else if c == b'(' {
            out.push(Tok::LParen);
            i += 1;
        } else {
            // Numbers, operators, parentheses, non-ASCII.
            let ch_len = q[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
            if !matches!(out.last(), Some(Tok::Other)) || c == b')' {
                out.push(Tok::Other);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_selects() {
        assert_eq!(check_select_only("SELECT a, b FROM t"), Ok(()));
        assert_eq!(check_select_only("select a from t;"), Ok(()));
        assert_eq!(
            check_select_only("WITH x AS (SELECT 1) SELECT * FROM x"),
            Ok(())
        );
        assert_eq!(
            check_select_only("SELECT 'DELETE; DROP' AS s FROM t -- DROP\n"),
            Ok(())
        );
        assert_eq!(check_select_only("SELECT \"update\" FROM t"), Ok(()));
        assert_eq!(
            check_select_only("SELECT name FROM pragma_table_info('t')"),
            Ok(())
        );
        assert_eq!(check_select_only("SELECT edit FROM t"), Ok(()));
        assert_eq!(
            check_select_only("SELECT replace(name, '+', '') FROM t"),
            Ok(())
        );
    }

    #[test]
    fn rejects_everything_else() {
        assert!(matches!(
            check_select_only("DELETE FROM t"),
            Err(SqlError::NotSelect(_))
        ));
        assert_eq!(
            check_select_only("SELECT 1; DROP TABLE t"),
            Err(SqlError::Multiple)
        );
        assert_eq!(
            check_select_only("ATTACH 'x' AS y"),
            Err(SqlError::NotSelect("ATTACH".into()))
        );
        assert_eq!(
            check_select_only("SELECT * FROM t WHERE 1; PRAGMA x"),
            Err(SqlError::Multiple)
        );
        assert_eq!(
            check_select_only("WITH x AS (SELECT 1) DELETE FROM t"),
            Err(SqlError::Forbidden("DELETE".into()))
        );
        assert!(check_select_only("SELECT load_extension('x')").is_err());
        assert!(check_select_only("SELECT * FROM pragma_compile_options").is_err());
        assert_eq!(check_select_only("   "), Err(SqlError::Empty));
        assert_eq!(check_select_only("SELECT 'x"), Err(SqlError::Unterminated));
        assert!(check_select_only("SELECT 1 RETURNING x").is_err());
        assert!(check_select_only("REPLACE INTO t VALUES (1)").is_err());
        assert!(check_select_only("WITH x AS (SELECT 1) REPLACE INTO t SELECT * FROM x").is_err());
    }

    #[test]
    fn quoted_names_do_not_bypass_the_function_lists() {
        for q in [
            "SELECT \"load_extension\"('x')",
            "SELECT [load_extension]('x')",
            "SELECT `LOAD_EXTENSION` ('x')",
            "SELECT \"writefile\"('/tmp/x', body) FROM t",
            "SELECT \"edit\"(body) FROM t",
            "SELECT * FROM \"pragma_database_list\"",
            "SELECT * FROM [pragma_compile_options]",
            "SELECT * FROM 'pragma_function_list'",
            "SELECT * FROM `PRAGMA_database_list`",
            "SELECT * FROM fsdir('/')",
        ] {
            assert!(
                matches!(check_select_only(q), Err(SqlError::ForbiddenFunction(_))),
                "{q}"
            );
        }
        // Quoted columns, literals and the permitted PRAGMA functions remain allowed.
        for q in [
            "SELECT \"edit\", \"load_extension\" FROM t",
            "SELECT 'writefile' AS s, 'it''s' FROM t",
            "SELECT name FROM \"pragma_table_info\"('t')",
            "SELECT \"a\"\"b\" FROM [t x] WHERE c = 'DROP'",
            "SELECT 1 /* ; DROP */ ;",
        ] {
            assert_eq!(check_select_only(q), Ok(()), "{q}");
        }
        assert_eq!(check_select_only("SELECT 1; 'x'"), Err(SqlError::Multiple));
        assert_eq!(check_select_only("'x'"), Err(SqlError::Empty));
    }
}
