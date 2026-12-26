//! Unit by magnitude (decision engine-F11, canonical layer 4.2): a query that picks the unit or
//! epoch of a time by the size of the value (`CASE WHEN x > 100000000000 THEN x / 1000 …`) guesses
//! instead of reading a schema signal. It is allowed only as a documented exception: the field
//! names the reason (`magnitude:`) and passes the untouched column as its raw value (`raw:`).
//! `flowN6 validate` warns about every such `CASE` feeding a datetime field without both.

use crate::load::Issue;
use crate::model::{Description, FieldType};

/// Smallest literal that counts as a magnitude threshold: 1e8 (Unix seconds of 1973; the Cocoa
/// offset 978307200, milliseconds, microseconds and nanoseconds thresholds are all larger).
const THRESHOLD: f64 = 1e8;

/// Warnings for datetime fields computed by a unit-by-magnitude `CASE` without `magnitude:` or
/// `raw:` (all queries: `source.query` and the variants).
pub fn warnings(d: &Description) -> Vec<Issue> {
    let mut queries: Vec<(String, &str)> = Vec::new();
    if let Some(q) = &d.source.query {
        queries.push(("source.query".into(), q));
    }
    for v in &d.source.variants {
        if let Some(q) = &v.query {
            queries.push((format!("variant {}", v.name), q));
        }
    }
    let mut out = Vec::new();
    for (at, q) in queries {
        for alias in magnitude_aliases(q) {
            for (name, f) in &d.fields {
                if f.ty != FieldType::Datetime || !f.from.eq_ignore_ascii_case(&alias) {
                    continue;
                }
                let mut missing = Vec::new();
                if f.magnitude.is_none() {
                    missing.push("`magnitude: <why no schema signal tells the unit>`");
                }
                if f.raw.is_none() {
                    missing.push("`raw: <untouched column>`");
                }
                if !missing.is_empty() {
                    out.push(Issue::new(
                        "magnitude",
                        format!("fields.{name}"),
                        format!(
                            "{at}: the unit of `{alias}` is chosen by the size of the value (CASE); \
                             split by schema into variants, or document the exception with {}",
                            missing.join(" and ")
                        ),
                    ));
                }
            }
        }
    }
    out
}

/// Aliases (`… END AS alias`) of the `CASE` expressions in `sql` that compare a value with a
/// magnitude threshold (a number ≥ 1e8) and compute the result (`*`, `/`, `+`, `-` in a `THEN`
/// or `ELSE`).
pub fn magnitude_aliases(sql: &str) -> Vec<String> {
    let s = strip_comments(sql).to_ascii_lowercase();
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(start) = find_word(&s, "case", i) {
        // The matching END (nested CASEs count).
        let mut depth = 0usize;
        let mut j = start;
        let mut end = None;
        while j < b.len() {
            if is_word_at(&s, j, "case") {
                depth += 1;
                j += 4;
            } else if is_word_at(&s, j, "end") {
                depth -= 1;
                if depth == 0 {
                    end = Some(j);
                    break;
                }
                j += 3;
            } else {
                j += 1;
            }
        }
        let Some(end) = end else { break };
        let body = &s[start..end];
        if has_threshold(body)
            && computes(body)
            && let Some(a) = alias_after(&s, start, end + 3)
        {
            out.push(a);
        }
        // Inner CASEs are part of this one.
        i = end + 3;
    }
    out
}

fn strip_comments(sql: &str) -> String {
    sql.lines()
        .map(|l| match l.find("--") {
            Some(p) => &l[..p],
            None => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn is_word_at(s: &str, i: usize, w: &str) -> bool {
    let b = s.as_bytes();
    // Bytes: `i` can lie inside a character (`'gelöscht'`).
    b[i..].starts_with(w.as_bytes())
        && (i == 0 || !is_ident(b[i - 1]))
        && b.get(i + w.len()).is_none_or(|c| !is_ident(*c))
}

fn find_word(s: &str, w: &str, from: usize) -> Option<usize> {
    let mut i = from;
    while let Some(p) = s.get(i..)?.find(w) {
        if is_word_at(s, i + p, w) {
            return Some(i + p);
        }
        i += p + w.len();
    }
    None
}

/// A comparison (`<`, `>`, `<=`, `>=`, `BETWEEN … AND`) with a number ≥ [`THRESHOLD`].
fn has_threshold(body: &str) -> bool {
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !is_ident(b[i - 1]) && b[i - 1] != b'.') {
            let st = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.' || b[i] == b'e') {
                i += 1;
            }
            let lit = &body[st..i];
            if lit.parse::<f64>().is_ok_and(|x| x >= THRESHOLD) {
                let before = body[..st].trim_end();
                if before.ends_with('<')
                    || before.ends_with('>')
                    || before.ends_with("<=")
                    || before.ends_with(">=")
                    || before.ends_with(" and") && body[..st].contains("between")
                    || before.ends_with("between")
                {
                    return true;
                }
            }
        } else {
            i += 1;
        }
    }
    false
}

/// A `THEN` or `ELSE` branch with arithmetic.
fn computes(body: &str) -> bool {
    let mut parts = body.split("then").skip(1);
    parts.any(|p| {
        let branch = p.split(" when ").next().unwrap_or(p);
        branch.contains(['*', '/', '+']) || branch.contains(" - ") || branch.contains(")-")
    })
}

/// Parenthesis depth at byte `at` of `s`.
fn depth_at(s: &str, at: usize) -> i32 {
    s.as_bytes()[..at].iter().fold(0, |d, c| match c {
        b'(' => d + 1,
        b')' => d - 1,
        _ => d,
    })
}

/// The alias of the expression whose `CASE` starts at `start` and ends before `from`: the first
/// `AS name` at the depth of the enclosing select list (the nearest `SELECT` before it), before
/// the next comma or `FROM` of that list. `NULLIF(CASE … END, 0) AS x` gives `x`.
fn alias_after(s: &str, start: usize, from: usize) -> Option<String> {
    let mut sel = None;
    let mut k = 0;
    while let Some(p) = find_word(s, "select", k) {
        if p >= start {
            break;
        }
        sel = Some(p);
        k = p + 6;
    }
    let list = sel.map_or(0, |p| depth_at(s, p));
    let b = s.as_bytes();
    let mut depth = depth_at(s, from);
    let mut i = from;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < list {
                    return None;
                }
            }
            b',' if depth == list => return None,
            _ => {}
        }
        if depth == list && is_word_at(s, i, "from") {
            return None;
        }
        if depth == list && is_word_at(s, i, "as") {
            let rest = s[i + 2..].trim_start();
            let rest = rest.trim_start_matches(['"', '`', '[']);
            let name: String = rest
                .bytes()
                .take_while(|c| is_ident(*c))
                .map(char::from)
                .collect();
            return (!name.is_empty()).then_some(name);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_unit_by_magnitude() {
        let q = "SELECT id,
          -- seconds before iOS 11: CASE WHEN x < 1 THEN x * 2 END AS commented
          CASE WHEN abs(m.date) < 100000000000 THEN m.date * 1000000000 ELSE m.date END AS msg_date,
          CASE WHEN m.read BETWEEN 1 AND 99999999999 THEN m.read * 1000000000 ELSE NULLIF(m.read, 0) END AS date_read,
          NULLIF(CASE WHEN v.t > 978307200 THEN v.t - 978307200 ELSE v.t END, 0) AS visit_time,
          CASE m.direction WHEN 1 THEN 'out' WHEN 2 THEN 'in' END AS direction,
          CASE WHEN (p.ll & 4294967295) >= 2147483648 THEN p.ll - 4294967296 ELSE p.ll END AS lat,
          CASE WHEN x > 1e11 THEN x ELSE 0 END AS no_arith
          FROM m";
        assert_eq!(
            magnitude_aliases(q),
            vec!["msg_date", "date_read", "visit_time", "lat"]
        );
    }

    #[test]
    fn text_beyond_ascii_does_not_panic() {
        let q = "SELECT CASE WHEN t.größe = 'gelöscht 削除' THEN 'é' ELSE 'ü' END AS zustand,
          CASE WHEN x > 1e11 THEN x / 1000 ELSE x END /* ä */ AS d FROM t";
        assert_eq!(magnitude_aliases(q), vec!["d"]);
    }

    #[test]
    fn warns_only_for_undocumented_datetime_fields() {
        let yaml = |extra: &str| {
            format!(
                r#"
schema: 1
id: ios/com.x/msgs
version: 1
app: {{ package: com.x, versions: [] }}
platform: ios
category: messaging
source:
  kind: sqlite
  path_glob: "a.db"
  query: "SELECT id, CASE WHEN d < 100000000000 THEN d * 1000 ELSE d END AS t, d AS t_raw, CASE WHEN (l & 4294967295) >= 2147483648 THEN l - 4294967296 ELSE l END AS lat FROM m"
fields:
  id: {{ from: id, type: string, key: true }}
  t: {{ from: t, type: datetime, format: unix_ms, tz: utc{extra} }}
  lat: {{ from: lat, type: float, nullable: true }}
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#
            )
        };
        let d = crate::parse_yaml(&yaml("")).expect("yaml");
        let w = warnings(&d);
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].at, "fields.t");
        assert!(w[0].message.contains("magnitude:") && w[0].message.contains("raw:"));
        let d = crate::parse_yaml(&yaml(", raw: t_raw")).expect("yaml");
        let w = warnings(&d);
        assert_eq!(w.len(), 1);
        assert!(w[0].message.contains("magnitude:") && !w[0].message.contains("raw:"));
        let d = crate::parse_yaml(&yaml(
            ", raw: t_raw, magnitude: \"milliseconds since 2.0, no schema change\"",
        ))
        .expect("yaml");
        assert!(warnings(&d).is_empty());
    }

    /// The catalog itself documents every unit-by-magnitude exception.
    #[test]
    fn catalog_has_no_undocumented_magnitude_case() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog/descriptions");
        let mut found = Vec::new();
        for f in crate::description_files(&root).expect("catalog") {
            // Descriptions that do not load are reported by their own checks.
            if let Ok(l) = crate::load_file(&f) {
                found.extend(
                    warnings(&l.desc)
                        .into_iter()
                        .map(|w| format!("{}: {w}", f.display())),
                );
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }
}
