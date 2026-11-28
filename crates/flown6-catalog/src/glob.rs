//! `path_glob` matching against the file list of an image (never against the host file system).
//!
//! Syntax: path segments separated by `/`. Within a segment `*` (any number of characters),
//! `?` (exactly one character), `[abc]`/`[a-z]`/`[!abc]` (character class). A segment `**` stands for
//! zero or more segments. `{a,b}` stands for alternatives (one level, not nested), e.g.
//! `BatteryLife/**/*.{PLSQL,PLSQL.gz}`. No regex otherwise.
//!
//! Case: exact by default; [`Glob::case_insensitive`] compares without it (for
//! Windows file systems – NTFS and FAT do not distinguish case, `USERS/…` is `Users/…`).
//!
//! Anchoring: a glob matches if it matches the whole path or a path suffix starting at a
//! segment boundary. So `data/data/x/databases/a.db` also matches
//! `userdata/data/data/x/databases/a.db` (partitions, prefixes in FFS archives).

#[derive(Debug, Clone)]
pub struct Glob {
    /// One alternative per expansion of the `{…}` groups; if one matches, the glob matches.
    alts: Vec<Vec<Segment>>,
    source: String,
    ci: bool,
}

#[derive(Debug, Clone)]
enum Segment {
    AnyDepth,
    Pattern(Vec<Token>),
}

#[derive(Debug, Clone)]
enum Token {
    Literal(char),
    Any,
    One,
    Class {
        negated: bool,
        items: Vec<(char, char)>,
    },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GlobError {
    #[error("path_glob is empty")]
    Empty,
    #[error("path_glob must not be absolute or contain `..`: {0}")]
    Escapes(String),
    #[error("incomplete character class in path_glob: {0}")]
    Class(String),
    #[error("incomplete or nested alternative {{…}} in path_glob: {0}")]
    Braces(String),
}

/// Maximum number of alternatives the `{…}` groups may produce.
const MAX_ALTS: usize = 64;
/// Maximum number of `{…}` groups (limits the recursion depth of `expand_braces`; more than
/// six groups with two alternatives each exceed [`MAX_ALTS`] anyway).
const MAX_GROUPS: usize = 16;

/// Multiply out `{a,b}` groups: `x{a,b}y{1,2}` → `xa y1`, `xa y2`, …
fn expand_braces(p: &str) -> Result<Vec<String>, GlobError> {
    let err = || GlobError::Braces(p.to_string());
    let Some(open) = p.find('{') else {
        if p.contains('}') {
            return Err(err());
        }
        return Ok(vec![p.to_string()]);
    };
    let close = p[open..].find('}').map(|i| open + i).ok_or_else(err)?;
    let inner = &p[open + 1..close];
    if inner.contains('{') || inner.contains('/') {
        return Err(err());
    }
    let mut out = Vec::new();
    for rest in expand_braces(&p[close + 1..])? {
        for alt in inner.split(',') {
            out.push(format!("{}{alt}{rest}", &p[..open]));
            if out.len() > MAX_ALTS {
                return Err(err());
            }
        }
    }
    Ok(out)
}

impl Glob {
    pub fn new(pattern: &str) -> Result<Glob, GlobError> {
        let trimmed = pattern.trim_start_matches('/');
        if trimmed.is_empty() {
            return Err(GlobError::Empty);
        }
        if trimmed.split('/').any(|s| s == "..") || pattern.contains('\\') {
            return Err(GlobError::Escapes(pattern.to_string()));
        }
        if trimmed.matches('{').count() > MAX_GROUPS {
            return Err(GlobError::Braces(pattern.to_string()));
        }
        let mut alts = Vec::new();
        for alt in expand_braces(trimmed)? {
            let mut segments = Vec::new();
            for seg in alt.split('/').filter(|s| !s.is_empty()) {
                if seg == "**" {
                    if !matches!(segments.last(), Some(Segment::AnyDepth)) {
                        segments.push(Segment::AnyDepth);
                    }
                    continue;
                }
                if seg == ".." {
                    return Err(GlobError::Escapes(pattern.to_string()));
                }
                segments.push(Segment::Pattern(parse_segment(seg, pattern)?));
            }
            if segments.is_empty() {
                return Err(GlobError::Empty);
            }
            alts.push(segments);
        }
        Ok(Glob {
            alts,
            source: pattern.to_string(),
            ci: false,
        })
    }

    /// The same glob, but case-insensitive.
    pub fn case_insensitive(mut self) -> Glob {
        self.ci = true;
        self
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// Does the glob match the path, anchored at any segment boundary?
    pub fn matches(&self, path: &str) -> bool {
        self.alts
            .iter()
            .any(|segs| matches_anchored(segs, path, self.ci))
    }

    /// Does the glob match the whole path (without suffix anchoring)?
    pub fn matches_exact(&self, path: &str) -> bool {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        self.alts
            .iter()
            .any(|segs| match_segments(segs, &parts, false, self.ci))
    }
}

fn matches_anchored(segments: &[Segment], path: &str, ci: bool) -> bool {
    // Fast exclusion without allocation: if the glob ends with a pattern, it must match the
    // file name. This rejects almost all paths before they are split.
    if let Some(Segment::Pattern(last)) = segments.last() {
        let name = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        if !match_tokens(last, name, ci) {
            return false;
        }
    }
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // Anchoring at any segment boundary = a leading `**`.
    !parts.is_empty() && match_segments(segments, &parts, true, ci)
}

fn parse_segment(seg: &str, whole: &str) -> Result<Vec<Token>, GlobError> {
    let chars: Vec<char> = seg.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if !matches!(out.last(), Some(Token::Any)) {
                    out.push(Token::Any);
                }
                i += 1;
            }
            '?' => {
                out.push(Token::One);
                i += 1;
            }
            '[' => {
                let mut j = i + 1;
                let negated = matches!(chars.get(j), Some('!') | Some('^'));
                if negated {
                    j += 1;
                }
                let mut items = Vec::new();
                let mut closed = false;
                while j < chars.len() {
                    if chars[j] == ']' && !items.is_empty() {
                        closed = true;
                        break;
                    }
                    let lo = chars[j];
                    if chars.get(j + 1) == Some(&'-') && chars.get(j + 2).is_some_and(|c| *c != ']')
                    {
                        items.push((lo, chars[j + 2]));
                        j += 3;
                    } else {
                        items.push((lo, lo));
                        j += 1;
                    }
                }
                if !closed {
                    return Err(GlobError::Class(whole.to_string()));
                }
                out.push(Token::Class { negated, items });
                i = j + 1;
            }
            c => {
                out.push(Token::Literal(c));
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Iterative like [`match_tokens`], one level up: backtracking only over the last `**`, so
/// at most segments × path parts steps – even with many `**` and deep paths from a
/// hostile image. `leading_any` acts like a leading `**`.
fn match_segments(segs: &[Segment], parts: &[&str], leading_any: bool, ci: bool) -> bool {
    let (mut si, mut pi) = (0usize, 0usize);
    // (segment where matching continues after the `**`; path part from which it has swallowed nothing so far)
    let mut star: Option<(usize, usize)> = leading_any.then_some((0, 0));
    while pi < parts.len() {
        match segs.get(si) {
            Some(Segment::AnyDepth) => {
                star = Some((si + 1, pi));
                si += 1;
            }
            Some(Segment::Pattern(tokens)) if match_tokens(tokens, parts[pi], ci) => {
                si += 1;
                pi += 1;
            }
            _ => match star {
                Some((resume, from)) => {
                    si = resume;
                    pi = from + 1;
                    star = Some((resume, from + 1));
                }
                None => return false,
            },
        }
    }
    segs[si..].iter().all(|s| matches!(s, Segment::AnyDepth))
}

fn match_tokens(tokens: &[Token], s: &str, ci: bool) -> bool {
    // Iterative matching with backtracking only over the last `*` (linear for usual patterns).
    // `si` and `ss` are byte positions at character boundaries; nothing is allocated.
    let (mut ti, mut si) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while let Some(c) = s[si..].chars().next() {
        match tokens.get(ti) {
            Some(Token::Any) => {
                star = Some((ti, si));
                ti += 1;
            }
            Some(t) if single_matches(t, c, ci) => {
                ti += 1;
                si += c.len_utf8();
            }
            _ => match star {
                Some((st, ss)) => {
                    let skip = s[ss..].chars().next().map_or(1, char::len_utf8);
                    ti = st + 1;
                    si = ss + skip;
                    star = Some((st, ss + skip));
                }
                None => return false,
            },
        }
    }
    tokens[ti..].iter().all(|t| matches!(t, Token::Any))
}

fn single_matches(t: &Token, c: char, ci: bool) -> bool {
    match t {
        Token::Literal(l) => *l == c || (ci && same_ci(*l, c)),
        Token::One => true,
        Token::Class { negated, items } => {
            let hit = |c: char| items.iter().any(|(lo, hi)| (*lo..=*hi).contains(&c));
            let any = hit(c) || (ci && (c.to_lowercase().any(hit) || c.to_uppercase().any(hit)));
            any != *negated
        }
        Token::Any => true,
    }
}

/// Same, case-insensitive (without allocation; characters with multi-character lowercase
/// forms are compared character by character).
fn same_ci(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(g: &str, p: &str) -> bool {
        Glob::new(g).expect("glob").matches(p)
    }

    #[test]
    fn literal_and_star() {
        assert!(m(
            "data/data/com.x/databases/msgstore*.db",
            "data/data/com.x/databases/msgstore.db"
        ));
        assert!(m(
            "data/data/com.x/databases/msgstore*.db",
            "data/data/com.x/databases/msgstore-1.db"
        ));
        assert!(!m(
            "data/data/com.x/databases/msgstore*.db",
            "data/data/com.x/databases/msgstore.db-wal"
        ));
        assert!(!m(
            "data/data/com.x/databases/*.db",
            "data/data/com.x/databases/sub/a.db"
        ));
    }

    #[test]
    fn case_insensitive() {
        let g = Glob::new("Users/*/NTUSER.DAT").expect("glob");
        assert!(!g.matches("p2/USERS/Jim/ntuser.dat"));
        let g = g.case_insensitive();
        assert!(g.matches("p2/USERS/Jim/ntuser.dat"));
        assert!(g.matches("Users/Jim/NTUSER.DAT"));
        assert!(!g.matches("Users/Jim/NTUSER.DAT.LOG1"));
        let g = Glob::new("Windows/[A-C]*/Ä.{txt,LOG}")
            .expect("glob")
            .case_insensitive();
        assert!(g.matches("WINDOWS/boot/ä.log"));
        assert!(!g.matches("WINDOWS/dir/ä.log"));
    }

    #[test]
    fn anchored_at_segment_boundary() {
        assert!(m("data/data/a/b.db", "userdata/data/data/a/b.db"));
        assert!(!m("data/data/a/b.db", "xdata/data/a/b.db"));
        assert!(Glob::new("data/a").expect("glob").matches_exact("data/a"));
        assert!(!Glob::new("data/a").expect("glob").matches_exact("x/data/a"));
    }

    #[test]
    fn double_star_and_classes() {
        assert!(m(
            "private/var/**/sms.db",
            "private/var/mobile/Library/SMS/sms.db"
        ));
        assert!(m("private/var/**/sms.db", "private/var/sms.db"));
        assert!(m("a/[0-9][0-9].txt", "a/42.txt"));
        assert!(!m("a/[!0-9]b", "a/1b"));
        assert!(m("a/?b", "a/xb"));
    }

    #[test]
    fn non_ascii_and_backtracking() {
        assert!(m("Users/*/Bilder/*ä*.jpg", "Users/jörg/Bilder/bär-1.jpg"));
        assert!(!m("Users/*/Bilder/*ä*.jpg", "Users/jörg/Bilder/bar-1.jpg"));
        assert!(m("a/*ab", "a/aaab"));
        assert!(m("**/*", "x/y/z"));
        assert!(!m("a/b", ""));
    }

    #[test]
    fn brace_alternatives() {
        assert!(m(
            "BatteryLife/**/*.{PLSQL,PLSQL.gz}",
            "x/BatteryLife/CurrentPowerlog.PLSQL"
        ));
        assert!(m(
            "BatteryLife/**/*.{PLSQL,PLSQL.gz}",
            "x/BatteryLife/Archives/p_1.PLSQL.gz"
        ));
        assert!(!m(
            "BatteryLife/**/*.{PLSQL,PLSQL.gz}",
            "x/BatteryLife/CurrentPowerlog.PLSQL-wal"
        ));
        assert!(m("{a,b}/x{1,2}.db", "b/x2.db"));
        assert!(!m("{a,b}/x{1,2}.db", "c/x2.db"));
        assert!(Glob::new("a{b").is_err());
        assert!(Glob::new("a{b/c}").is_err());
        assert!(Glob::new("{..,x}/a").is_err());
        // Many groups with one alternative each: previously one recursion level per group.
        assert!(Glob::new(&"{a}".repeat(100_000)).is_err());
        assert!(m("{a}{b}{c}/x", "abc/x"));
    }

    #[test]
    fn many_double_stars_do_not_backtrack_exponentially() {
        // Hostile image (deep path) × glob with several `**`: previously C(n, k) steps.
        let g = Glob::new("**/a/**/a/**/a/**/a/**/a/**/a/**/b/c").expect("glob");
        let path = format!("{}c", "a/".repeat(400));
        let start = std::time::Instant::now();
        assert!(!g.matches(&path));
        assert!(!g.matches_exact(&path));
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert!(g.matches(&format!("{}b/c", "a/".repeat(400))));
        // Semantics of `**` stay: zero or more segments, at every position.
        assert!(m("**", "x"));
        assert!(!m("**", ""));
        assert!(m("a/**", "a"));
        assert!(m("a/**", "x/a/b/c"));
        assert!(m("**/a/**/b", "a/b"));
        assert!(m("**/a/**/b", "x/a/y/z/b"));
        assert!(!m("**/a/**/b", "x/b/y/a"));
        assert!(m("a/**/b/**/c", "a/b/b/c/c"));
        assert!(!m("a/**/b/**/c", "a/c/b"));
        let exact = Glob::new("a/**/c").expect("glob");
        assert!(exact.matches_exact("a/c") && exact.matches_exact("a/b/b/c"));
        assert!(!exact.matches_exact("x/a/c") && !exact.matches_exact("a/c/x"));
    }

    /// The previous recursive version as a reference for the iterative matching.
    fn reference(segs: &[Segment], parts: &[&str]) -> bool {
        match segs.split_first() {
            None => parts.is_empty(),
            Some((Segment::AnyDepth, rest)) => {
                (0..=parts.len()).any(|skip| reference(rest, &parts[skip..]))
            }
            Some((Segment::Pattern(tokens), rest)) => match parts.split_first() {
                Some((first, remaining)) => {
                    match_tokens(tokens, first, false) && reference(rest, remaining)
                }
                None => false,
            },
        }
    }

    #[test]
    fn iterative_matcher_agrees_with_the_recursive_reference() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let seg = ["a", "b", "*", "a*", "**", "?", "**"];
        let part = ["a", "b", "ab", "c"];
        for _ in 0..20_000 {
            let pattern: Vec<&str> = (0..1 + next(6)).map(|_| seg[next(7) as usize]).collect();
            let path: Vec<&str> = (0..next(7)).map(|_| part[next(4) as usize]).collect();
            let g = Glob::new(&pattern.join("/")).expect("glob");
            let p = path.join("/");
            let segs = &g.alts[0];
            assert_eq!(
                g.matches_exact(&p),
                reference(segs, &path),
                "{pattern:?} {p}"
            );
            let anchored = (0..path.len()).any(|s| reference(segs, &path[s..]));
            assert_eq!(g.matches(&p), anchored, "{pattern:?} ~ {p}");
        }
    }

    #[test]
    fn rejects_escapes() {
        assert!(Glob::new("../etc/passwd").is_err());
        assert!(Glob::new("a/../../b").is_err());
        assert!(Glob::new("a/[bc").is_err());
        assert!(Glob::new("").is_err());
    }
}
