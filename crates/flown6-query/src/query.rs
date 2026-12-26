//! Query parameters → SQL. The same logic lives in the sql.js adapter (`web/src/adapter/sqljs.ts`);
//! always mirror changes there (the comparison test `web/scripts/compare.mjs` checks both).
//!
//! Parameters (all optional):
//! - Scope: `description`, `descriptions` (comma list), `category`, `group`
//! - `q` full-text search via FTS5 (`artifacts_fts`), words as prefix phrases, AND-combined
//! - `from`/`to` Unix milliseconds, half-open [from, to)
//! - `errors=only`, `timed=1`, `hasMedia=1`, `bookmarked=only`
//! - `kind=images,video,…` file kind of the linked medium ([`KINDS`]): subcategories of "Media"
//!   and "Documents" across all descriptions (including chat attachments). A filter, not a scope.
//! - `deleted=only|exclude` (deleted = recovered artifacts; default: shown)
//! - `carved=only|exclude|nofragments` (file carving, ADR 0028: only carved files, without them,
//!   or only without the incomplete ones; independent of `deleted`; default: shown)
//! - `dedupe=1` (merge duplicates: same content in the same description; [`DEDUPE`])
//! - `fileOnce=1` (each file once: only without scope, see [`file_once`])
//! - `sources=a,b` (sources of a merged case: path under `a/` or `b/`)
//! - `folders=["a/b",…]` + `foldersMode=include|exclude` + `foldersRecursive=1|0`: folder filter
//!   (ADR 0069, [`crate::folders`]): records read from files in or below these folders
//! - `tagMode=any|none|with|without` + `tags=1,2`, `commentMode=any|none`
//! - List matching (ADR 0019): `listMode=with|without` + `lists=1,2`, `alerts=only` (hits of a
//!   list with effect "Highlight"), `known=exclude|only` (hits of a "Known" list)
//! - Column filters `f.<column>=<text>` (partial word), `f.<column>=@<from>..<to>` (milliseconds),
//!   `f.<column>==["a","b"]` (one of these exact values; `""` = empty) or `f.<column>=#<min>..<max>`
//!   (number, inclusive, either bound may be missing)
//! - `sort=<column>.asc|desc`, `offset`, `limit`
//!
//! Columns: `id`, `ts`, `description`, `path`, `sha256`, `sourceRef`, `error`, `summary`, `d.<field>`,
//! `c.<field>|<field>…` (first non-empty of these fields: one column over collections that name
//! the same thing differently).

use crate::carved::Mode;
use crate::catalog::{CaseCatalog, jpath};
use crate::time::iso_from_ms;
use rusqlite::types::Value;
use std::collections::HashMap;

pub type Params = HashMap<String, String>;

/// Deleted (Q3): recovered from an earlier state, `source_ref` with `recovered:` (ADR 0016).
/// Same expression in the sql.js adapter (`web/src/adapter/sql.ts`).
pub const DELETED: &str = "(substr(a.source_ref, 1, 10) = 'recovered:')";

/// Carved file (ADR 0028): found in unallocated space, complete (`file-carved`) or as a
/// fragment (`file-carved-fragment`). Rows from the unallocated area of an SQLite file
/// (`recovered:carved:…`, ADR 0025) are not included. Same expressions in the sql.js adapter
/// (`web/src/adapter/sql.ts`).
pub const CARVED: &str = "(substr(a.source_ref, 1, 22) = 'recovered:file-carved:' OR substr(a.source_ref, 1, 31) = 'recovered:file-carved-fragment:')";
/// Incomplete carved file (fragment).
pub const CARVED_FRAGMENT: &str =
    "(substr(a.source_ref, 1, 31) = 'recovered:file-carved-fragment:')";

/// Merge duplicates (`dedupe=1`, default in the viewer): per description and identical content
/// (`data`) only one record, a non-deleted one before a recovered one, otherwise the smallest
/// ID. Precomputed from schema 8 (`duplicates`, [`DEDUPE`]); before that live ([`DEDUPE_LIVE`], with
/// millions of records seconds per query). Same expressions in the sql.js adapter
/// (`web/src/adapter/sql.ts`).
pub const DEDUPE: &str = "NOT EXISTS (SELECT 1 FROM duplicates dup WHERE dup.artifact_id = a.id)";
/// Timeline with duplicate groups (schema 10, ADR 0072): only duplicates with identical content
/// are merged; copies of a file at other paths (`by_hash`) have their own times and stay.
pub const DEDUPE_EVENTS: &str = "NOT EXISTS (SELECT 1 FROM dup_groups dup WHERE dup.artifact_id = a.id AND dup.ord > 0 AND dup.by_hash = 0)";
pub const DEDUPE_LIVE: &str = "a.id IN (SELECT min((substr(d.source_ref, 1, 10) = 'recovered:') * 1000000000000 + d.id) % 1000000000000 \
     FROM artifacts d GROUP BY d.description_id, d.data)";

/// Start of the clause "merge duplicates" with filters ([`dedupe_per_filter`], ADR 0072): it can
/// only leave out records ranked after another one of their group (`dup_groups.ord > 0`).
pub const DEDUPE_PER_FILTER: &str = "NOT EXISTS (SELECT 1 FROM dup_groups dg JOIN dup_groups dgb ON dgb.rep = dg.rep AND dgb.ord < dg.ord";

/// `w` contains the precomputed clause "merge duplicates" ([`DEDUPE`]).
pub fn has_dedupe(w: &Sql) -> bool {
    w.clauses.iter().any(|c| is_dedupe(c))
}

/// The precomputed clause "merge duplicates" (records or timeline)?
pub fn is_dedupe(c: &str) -> bool {
    c == DEDUPE || c == DEDUPE_EVENTS
}

/// `w` without [`DEDUPE`] (the clause binds no values). For the paths via the counters that
/// subtract the precomputed duplicates.
pub fn without_dedupe(w: &Sql) -> Sql {
    Sql {
        clauses: w
            .clauses
            .iter()
            .filter(|c| !is_dedupe(c))
            .cloned()
            .collect(),
        values: w.values.clone(),
    }
}

/// Check of full-text hits against the values of the record (G4), after the full-text clause.
pub const VALUES_CHECK: &str = "flown6_values_match(a.data, ?)";

/// Whether the hits of the full-text expression `q` need [`VALUES_CHECK`].
pub fn values_check(cat: &CaseCatalog, q: &str) -> bool {
    let keys = cat.key_tokens.get_or_init(|| {
        let mut names: Vec<&str> = vec![];
        for d in &cat.descs {
            names.extend(d.parsed.as_ref()?.fields.keys().map(String::as_str));
        }
        Some(flown6_case::lists::key_tokens(names))
    });
    keys.as_ref()
        .is_none_or(|k| flown6_case::lists::needs_values_check(q, k))
}

#[derive(Default, Debug, Clone)]
pub struct Sql {
    pub clauses: Vec<String>,
    pub values: Vec<Value>,
}

impl Sql {
    pub fn push(&mut self, clause: impl Into<String>, values: Vec<Value>) {
        self.clauses.push(clause.into());
        self.values.extend(values);
    }

    /// Full-text search over the records and, if the sidecar has them, over transcripts and
    /// translations (ADR 0071).
    ///
    /// The index covers the raw JSON of the records, keys included: a word that is (the start
    /// of) a field name or `null` would hit every record of a kind. Then the hits are checked
    /// against the values (`flown6_values_match`, G4); other searches stay as they are.
    pub fn push_search(&mut self, cat: &CaseCatalog, q: String) {
        let check = values_check(cat, &q);
        if cat.enriched.load(std::sync::atomic::Ordering::Relaxed) {
            let fts = if check {
                "(a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?) AND flown6_values_match(a.data, ?))"
            } else {
                "a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?)"
            };
            let n = 1 + usize::from(check) + flown6_case::enrich::SEARCH_PARAMS;
            self.push(
                format!("({fts} OR {})", enriched_search()),
                vec![Value::Text(q); n],
            );
        } else {
            self.push(
                "a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?)",
                vec![Value::Text(q.clone())],
            );
            if check {
                self.push(VALUES_CHECK, vec![Value::Text(q)]);
            }
        }
    }

    pub fn sql(&self) -> String {
        if self.clauses.is_empty() {
            "1=1".into()
        } else {
            self.clauses.join(" AND ")
        }
    }
}

/// Condition "has a transcript / translation" on `artifacts a`.
fn enriched_has(what: &str) -> String {
    match what {
        "transcript" => "a.id IN (SELECT am.artifact_id FROM artifact_media am JOIN notes.ai_transcripts t \
             ON t.sha256 = am.media_sha256 WHERE t.status = 'ok')"
            .into(),
        _ => "a.record_key IN (SELECT r.record_key FROM notes.ai_text_refs r JOIN notes.ai_translations x \
             ON x.text_sha256 = r.text_sha256 WHERE x.status = 'ok')"
            .into(),
    }
}

/// Condition "transcript or translation matches" on `artifacts a`
/// (`flown6_case::enrich::SEARCH_PARAMS` parameters).
fn enriched_search() -> &'static str {
    static S: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    S.get_or_init(|| flown6_case::enrich::search_sql("notes"))
}

pub fn like_value(s: &str) -> Value {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    Value::Text(format!("%{escaped}%"))
}

/// Search text → FTS5 expression: each word as a phrase with prefix star, all AND-combined.
pub fn fts_query(q: &str) -> Option<String> {
    // Control characters separate like whitespace: a NUL byte would otherwise end the expression in the
    // middle of the phrase (FTS5 reports "unterminated string").
    let parts: Vec<String> = q
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

pub fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

/// Only the descriptions in which `hits` (from the per-description counters) finds something, if
/// together they have at most a fifth of the records: then SQLite reads only these via
/// `artifacts_desc_ts` instead of all records. `None`: counters unknown or no benefit.
fn few_descs(
    cat: &CaseCatalog,
    hits: impl Fn(&crate::catalog::DescCounts) -> i64,
) -> Option<(String, Vec<Value>)> {
    let counts = cat.desc_counts.as_ref()?;
    let total: i64 = counts.values().map(|c| c.0).sum();
    let mut ids: Vec<String> = vec![];
    let mut rows = 0i64;
    for (id, c) in counts {
        if hits(c) > 0 {
            ids.push(id.clone());
            rows += c.0;
        }
    }
    if rows.saturating_mul(5) > total {
        return None;
    }
    ids.sort();
    Some(in_list("a.description_id", &ids))
}

fn in_list(expr: &str, ids: &[String]) -> (String, Vec<Value>) {
    if ids.is_empty() {
        ("0".into(), vec![])
    } else {
        (
            format!("{expr} IN ({})", placeholders(ids.len())),
            ids.iter().map(|s| text(s)).collect(),
        )
    }
}

fn get<'a>(p: &'a Params, key: &str) -> Option<&'a str> {
    p.get(key).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn ms(p: &Params, key: &str) -> Option<i64> {
    get(p, key)
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.floor() as i64)
}

/// Millisecond parameter (`from`, `to`).
pub fn param_ms(p: &Params, key: &str) -> Option<i64> {
    ms(p, key)
}

/// Selection of the "Carving" filter (`carved=…`, ADR 0028).
pub fn carved_mode(p: &Params) -> Option<Mode> {
    Mode::parse(get(p, "carved"))
}

/// Location of the carved artifacts, if already computed ([`crate::carved`]).
pub fn carved_index(cat: &CaseCatalog) -> Option<&crate::carved::CarvedIndex> {
    if !cat.derived {
        return None;
    }
    cat.carved
        .get()
        .and_then(|x| x.as_ref())
        .filter(|ix| !ix.is_rejected())
}

/// The same query without the "Carving" filter.
pub fn without_carved(p: &Params) -> Params {
    let mut q = p.clone();
    q.remove("carved");
    q
}

/// `from` or `to` is set.
pub fn has_range(p: &Params) -> bool {
    ms(p, "from").is_some() || ms(p, "to").is_some()
}

/// Descriptions in the scope of the query; `None` = all.
pub fn scope_ids(p: &Params, cat: &CaseCatalog) -> Option<Vec<String>> {
    if let Some(d) = get(p, "description") {
        return Some(vec![d.to_string()]);
    }
    if let Some(list) = get(p, "descriptions") {
        return Some(
            list.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        );
    }
    if let Some(c) = get(p, "category").filter(|c| *c != "all") {
        return Some(cat.ids_where(|d| d.category() == c && !d.hidden()));
    }
    if let Some(g) = get(p, "group").filter(|g| *g != "all") {
        return Some(cat.ids_where(|d| d.group() == g && !d.hidden()));
    }
    None
}

#[derive(Clone, Copy)]
pub struct Opts {
    /// Apply the scope (description/category/group).
    pub scope: bool,
    /// Apply `from`/`to` to `a.ts`.
    pub range: bool,
    /// Apply the column filters `f.*`.
    pub columns: bool,
    /// Timeline events: `f.ts` applies to the event time and is filtered outside.
    pub events: bool,
}

pub const ALL: Opts = Opts {
    scope: true,
    range: true,
    columns: true,
    events: false,
};

pub fn ids(list: &str) -> Vec<Value> {
    list.split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .map(Value::Integer)
        .collect()
}

/// Tag, comment and bookmark filters on a target: `target` is the expression of the target
/// (`t:<description>|<thread>` for conversations). Written as a set query (`IN`), so that
/// SQLite collects the few annotated targets once instead of looking them up per row. Same
/// meaning as `EXISTS (… WHERE x.target = <target>)`: `target` is never NULL.
pub fn annotation_filters(w: &mut Sql, p: &Params, target: &str) {
    annotations(w, p, &|table, alias, cond, neg| {
        let cond = cond.map(|c| format!(" WHERE {c}")).unwrap_or_default();
        format!(
            "{target} {}IN (SELECT {alias}.target FROM {table} {alias}{cond})",
            if neg { "NOT " } else { "" }
        )
    });
}

/// Like [`annotation_filters`] for artifacts (`r:<record_key>`), via the index on `record_key`.
pub fn artifact_annotation_filters(w: &mut Sql, p: &Params) {
    annotations(w, p, &|table, alias, cond, neg| {
        let cond = cond.map(|c| format!(" AND {c}")).unwrap_or_default();
        format!(
            "a.record_key {}IN (SELECT substr({alias}.target, 3) FROM {table} {alias} WHERE substr({alias}.target, 1, 2) = 'r:'{cond})",
            if neg { "NOT " } else { "" }
        )
    });
}

type AnnotationClause<'a> = &'a dyn Fn(&str, &str, Option<String>, bool) -> String;

fn annotations(w: &mut Sql, p: &Params, clause: AnnotationClause) {
    let tag_ids = get(p, "tags").map(ids).unwrap_or_default();
    let tags = "notes.tag_links";
    let with_ids = || Some(format!("tl.tag_id IN ({})", placeholders(tag_ids.len())));
    match get(p, "tagMode") {
        Some("any") => w.push(clause(tags, "tl", None, false), vec![]),
        Some("none") => w.push(clause(tags, "tl", None, true), vec![]),
        Some("with") if !tag_ids.is_empty() => {
            w.push(clause(tags, "tl", with_ids(), false), tag_ids.clone())
        }
        Some("without") if !tag_ids.is_empty() => {
            w.push(clause(tags, "tl", with_ids(), true), tag_ids.clone())
        }
        _ => {}
    }
    match get(p, "commentMode") {
        Some("any") => w.push(clause("notes.notes", "nt", None, false), vec![]),
        Some("none") => w.push(clause("notes.notes", "nt", None, true), vec![]),
        _ => {}
    }
    if get(p, "bookmarked") == Some("only") {
        // Bookmarks are the tag "Lesezeichen".
        w.push(clause("(SELECT l.target FROM notes.tag_links l JOIN notes.tags tg ON tg.id = l.tag_id WHERE tg.name = 'Lesezeichen')", "bm", None, false), vec![]);
    }
}

/// Filter of list matching (ADR 0019) on records, via `notes.list_hits`. Selections with many
/// hits go through the kept ID sets of the case ([`crate::list_sets`], G10).
pub fn list_filters(w: &mut Sql, p: &Params, cat: &CaseCatalog) {
    use crate::list_sets::ListSel;
    let hits = |cond: &str, neg: bool| {
        format!(
            "a.record_key {}IN (SELECT lh.record_key FROM notes.list_hits lh{cond})",
            if neg { "NOT " } else { "" }
        )
    };
    let by_policy = |policy: &str| {
        format!(" JOIN notes.lists ll ON ll.id = lh.list_id WHERE ll.policy = '{policy}'")
    };
    let list_ids = get(p, "lists").map(ids).unwrap_or_default();
    if !list_ids.is_empty() {
        let neg = get(p, "listMode") == Some("without");
        let mut sorted: Vec<i64> = list_ids
            .iter()
            .filter_map(|v| match v {
                Value::Integer(i) => Some(*i),
                _ => None,
            })
            .collect();
        sorted.sort_unstable();
        sorted.dedup();
        if !cat.lists.push(w, &ListSel::Lists(sorted), neg) {
            let cond = format!(" WHERE lh.list_id IN ({})", placeholders(list_ids.len()));
            w.push(hits(&cond, neg), list_ids);
        }
    }
    let policy = |w: &mut Sql, name: &'static str, neg: bool| {
        if !cat.lists.push(w, &ListSel::Policy(name), neg) {
            w.push(hits(&by_policy(name), neg), vec![]);
        }
    };
    if get(p, "alerts") == Some("only") {
        policy(w, "alert", false);
    }
    match get(p, "known") {
        Some("exclude") => policy(w, "known", true),
        Some("only") => policy(w, "known", false),
        _ => {}
    }
}

/// Whether the filters of `p` may read the sidecar (annotations, lists, transcripts), decided
/// from the parameters alone: [`artifact_where`] can resolve a content or list filter with
/// queries of its own (seconds), too much for a caller on the async runtime. Never `false` for
/// clauses that name `notes.`; `true` for a filter with an unknown value costs only a cache hit.
pub fn may_read_sidecar(p: &Params, cat: &CaseCatalog) -> bool {
    const KEYS: [&str; 8] = [
        "tagMode",
        "commentMode",
        "bookmarked",
        "lists",
        "listMode",
        "alerts",
        "known",
        "enriched",
    ];
    KEYS.iter().any(|k| get(p, k).is_some())
        || (get(p, "q").is_some() && cat.enriched.load(std::sync::atomic::Ordering::Relaxed))
}

/// Expression of an artifact column (for filtering and sorting).
pub fn column(key: &str) -> Option<(String, Vec<Value>)> {
    let plain = |s: &str| Some((s.to_string(), vec![]));
    match key {
        "id" => plain("a.id"),
        "ts" => plain("a.ts"),
        "description" => plain("a.description_id"),
        "path" => plain("s.path"),
        "sha256" => plain("s.sha256"),
        "sourceRef" => plain("a.source_ref"),
        "error" => plain("a.error"),
        "summary" => plain("a.data"),
        k => {
            if let Some(list) = k.strip_prefix("c.") {
                let fields: Vec<&str> = list.split('|').collect();
                if fields.is_empty() || fields.len() > 16 || !fields.iter().all(|f| data_field(f)) {
                    return None;
                }
                let parts = vec!["nullif(json_extract(a.data, ?), '')"; fields.len()];
                // `coalesce` needs two arguments: one field stands alone.
                return Some((
                    if parts.len() == 1 {
                        parts[0].to_string()
                    } else {
                        format!("coalesce({})", parts.join(", "))
                    },
                    fields.iter().map(|f| text(&jpath(f))).collect(),
                ));
            }
            k.strip_prefix("d.")
                .filter(|f| data_field(f))
                .map(|f| ("json_extract(a.data, ?)".to_string(), vec![text(&jpath(f))]))
        }
    }
}

/// `=["a","b"]` → the exact values (at most 200).
pub fn parse_values(v: &str) -> Option<Vec<String>> {
    let list: Vec<String> = serde_json::from_str(v.strip_prefix('=')?).ok()?;
    (!list.is_empty() && list.len() <= 200).then_some(list)
}

/// `#<min>..<max>` → inclusive number range; either bound may be missing, not both.
pub fn parse_numbers(v: &str) -> Option<(Option<f64>, Option<f64>)> {
    let (a, b) = v.strip_prefix('#')?.split_once("..")?;
    let num = |s: &str| -> Option<Option<f64>> {
        let s = s.trim();
        if s.is_empty() {
            return Some(None);
        }
        s.parse::<f64>().ok().filter(|n| n.is_finite()).map(Some)
    };
    let (a, b) = (num(a)?, num(b)?);
    (a.is_some() || b.is_some()).then_some((a, b))
}

/// Field name from the query (`d.<field>`) that is usable as a JSON path. A backslash would give
/// an invalid path via [`jpath`] (`$."a\"`), and SQLite then aborts the query; field names of
/// description files contain none.
fn data_field(f: &str) -> bool {
    !f.is_empty() && !f.contains('\\')
}

/// `@<from>..<to>` (milliseconds) → half-open range.
pub fn parse_range(v: &str) -> Option<(i64, i64)> {
    let (a, b) = v.strip_prefix('@')?.split_once("..")?;
    let a = a.trim().parse::<f64>().ok()?;
    let b = b.trim().parse::<f64>().ok()?;
    (a.is_finite() && b.is_finite()).then_some((a.floor() as i64, b.ceil() as i64))
}

/// A time column filter that is not a range (`@from..to`): `f.ts` and `f.d.<field>` where every
/// description with that field declares it a date. Without the check `f.ts` was silently ignored
/// (the list looked filtered but showed everything) and a date field fell back to a text search
/// over the stored value (usually no hits). Likewise a time range `from`/`to` that is not a
/// number. The API answers 400 with the returned message.
pub fn invalid_time_filter(p: &Params, cat: &CaseCatalog) -> Option<String> {
    for k in ["from", "to"] {
        if let Some(v) = get(p, k)
            && ms(p, k).is_none()
        {
            return Some(format!("Time range {k}: expected milliseconds, got {v:?}"));
        }
    }
    for (k, v) in p {
        let Some(key) = k.strip_prefix("f.") else {
            continue;
        };
        let v = v.trim();
        if v.is_empty() || parse_range(v).is_some() {
            continue;
        }
        let date = if key == "ts" {
            true
        } else if let Some(f) = key.strip_prefix("d.").filter(|f| data_field(f)) {
            let mut types = cat
                .descs
                .iter()
                .filter_map(|d| d.parsed.as_ref()?.fields.get(f))
                .map(|x| x.ty == flown6_catalog::FieldType::Datetime)
                .peekable();
            types.peek().is_some() && types.all(|is_date| is_date)
        } else {
            false
        };
        if date {
            return Some(format!(
                "Time filter {k}: expected a range @<from ms>..<to ms>, got {v:?}"
            ));
        }
    }
    None
}

fn description_match(cat: &CaseCatalog, needle: &str) -> Vec<String> {
    let n = needle.to_lowercase();
    cat.ids_where(|d| d.id.to_lowercase().contains(&n) || d.title().to_lowercase().contains(&n))
}

/// Clause of the kept hits of the content filter ([`crate::content_hits`]).
pub const HIT_LIST: &str = "a.id IN (SELECT value FROM json_each(?))";

/// Content filter on the values of a record only (decision R2, ADR 0067 addendum): some value
/// of `a.data`, at any depth, contains the text (one `LIKE` parameter). Field names do not
/// count: `message_type` must not match every message that has such a field, nor `url` every
/// browser record. `true`/`false` read as in the JSON text. Same expression in the sql.js
/// adapter (`web/src/adapter/sql.ts`, `SUMMARY_VALUES`).
pub const SUMMARY_VALUES: &str = "EXISTS (SELECT 1 FROM json_tree(a.data) jt WHERE jt.atom IS NOT NULL AND \
     (CASE jt.type WHEN 'true' THEN 'true' WHEN 'false' THEN 'false' ELSE CAST(jt.atom AS TEXT) END) \
     LIKE ? ESCAPE '\\')";

/// Whether the stored JSON text contains `value` as it is wherever a value contains it: true
/// unless JSON escapes one of its characters (quote, backslash, control characters). Only then
/// may the cheap `LIKE` over the whole text and the trigram index (over the same text) narrow
/// the candidates before the values-only check.
pub fn raw_text_superset(value: &str) -> bool {
    !value
        .chars()
        .any(|c| c == '"' || c == '\\' || c.is_control())
}

/// `f.summary` (column "Content"): see [`SUMMARY_VALUES`]. With the content index (ADR 0067)
/// the candidates come from its trigrams, checked hits are kept per value
/// ([`crate::content_hits`]).
fn summary_filter(w: &mut Sql, cat: &CaseCatalog, value: &str, events: bool) {
    let like = like_value(value);
    let raw = raw_text_superset(value);
    if raw
        && let Some(hits) = &cat.content_index
        && let Some(m) = content_index_query(value)
    {
        // Checked hits, kept per value: every further query of the view only looks them up.
        // Event queries start from the hits ([`HIT_LIST`], the API reads the events per hit);
        // with many hits SQLite would read the events of the time range and test each against
        // the list (seconds per range), so they check the candidates themselves.
        if let Some(ids) = hits.get(value, &m, &like)
            && (!events || crate::content_hits::count(&ids) <= crate::content_hits::EVENTS_MAX)
        {
            w.push(HIT_LIST, vec![Value::Text(ids.to_string())]);
            return;
        }
        // Too many hits to keep: candidates from the trigram index (ADR 0067), each checked
        // with the same conditions as without the index.
        w.push(
            format!(
                "a.id IN ({}) AND CAST(a.data AS TEXT) LIKE ? ESCAPE '\\' AND {SUMMARY_VALUES}",
                hits.match_sql()
            ),
            vec![text(&m), like.clone(), like],
        );
        return;
    }
    if raw {
        w.push(
            format!("CAST(a.data AS TEXT) LIKE ? ESCAPE '\\' AND {SUMMARY_VALUES}"),
            vec![like.clone(), like],
        );
    } else {
        w.push(SUMMARY_VALUES, vec![like]);
    }
}

/// Search expression for the content index (ADR 0067): all trigrams of the value, AND-combined.
/// Every record containing the value contains them (the index folds case also beyond ASCII), so
/// the hits are a superset that the caller checks with `LIKE`. As single trigrams, not as a
/// phrase or `LIKE`: with `detail=none` FTS5 would otherwise read every candidate itself.
/// `None` below three characters (no trigram).
pub fn content_index_query(value: &str) -> Option<String> {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() < 3 || chars.contains(&'\0') {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let terms: Vec<String> = chars
        .windows(3)
        .map(|w| w.iter().collect::<String>())
        .filter(|t| seen.insert(t.to_lowercase()))
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    Some(terms.join(" AND "))
}

fn column_filter(w: &mut Sql, cat: &CaseCatalog, key: &str, raw: &str, events: bool) {
    let value = raw.trim();
    if value.is_empty() || (events && key == "ts") {
        return;
    }
    if let Some((a, b)) = parse_range(value) {
        if key == "ts" {
            w.push(
                "(a.ts >= ? AND a.ts < ?)",
                vec![
                    Value::Integer(a.saturating_mul(1_000_000)),
                    Value::Integer(b.saturating_mul(1_000_000)),
                ],
            );
            return;
        }
        if let Some(f) = key.strip_prefix("d.").filter(|f| data_field(f)) {
            let jp = text(&jpath(f));
            w.push(
                "(json_extract(a.data, ?) >= ? AND json_extract(a.data, ?) < ?)",
                vec![jp.clone(), text(&iso_from_ms(a)), jp, text(&iso_from_ms(b))],
            );
            return;
        }
    }
    if key == "ts" {
        return;
    }
    if key == "description" {
        let (c, v) = in_list("a.description_id", &description_match(cat, value));
        w.push(c, v);
        return;
    }
    if key == "summary" {
        summary_filter(w, cat, value, events);
        return;
    }
    if key != "summary"
        && let Some(list) = parse_values(value)
        && let Some((expr, vals)) = column(key)
    {
        // One of the exact values; the empty value also stands for "no value".
        let named: Vec<&String> = list.iter().filter(|s| !s.is_empty()).collect();
        let mut parts = vec![];
        let mut all = vec![];
        if !named.is_empty() {
            parts.push(format!(
                "CAST({expr} AS TEXT) IN ({})",
                placeholders(named.len())
            ));
            all.extend(vals.iter().cloned());
            all.extend(named.iter().map(|s| text(s)));
        }
        if named.len() < list.len() {
            parts.push(format!("{expr} IS NULL OR CAST({expr} AS TEXT) = ''"));
            all.extend(vals.iter().cloned());
            all.extend(vals.iter().cloned());
        }
        w.push(format!("({})", parts.join(" OR ")), all);
        return;
    }
    if key != "summary"
        && let Some((min, max)) = parse_numbers(value)
        && let Some((expr, vals)) = column(key)
    {
        let mut parts = vec![];
        let mut all = vec![];
        for (op, bound) in [(">=", min), ("<=", max)] {
            if let Some(n) = bound {
                parts.push(format!("CAST({expr} AS REAL) {op} ?"));
                all.extend(vals.iter().cloned());
                all.push(Value::Real(n));
            }
        }
        // Only values that are numbers: text would count as 0.
        parts.push(format!("typeof({expr}) IN ('integer', 'real')"));
        all.extend(vals.iter().cloned());
        w.push(format!("({})", parts.join(" AND ")), all);
        return;
    }
    if let Some((expr, mut vals)) = column(key) {
        vals.push(like_value(value));
        w.push(format!("CAST({expr} AS TEXT) LIKE ? ESCAPE '\\'"), vals);
    } else if key.strip_prefix("d.").is_some_and(|f| !f.is_empty()) {
        // Field that cannot exist: nothing matches (instead of silently skipping the filter).
        w.push("0", vec![]);
    }
}

/// File kinds of the subcategories: first those of "Media", then those of "Documents". The keys
/// are the `subcategoryKey` of the canonical data layer. Same list in `web/src/adapter/sql.ts`.
pub const MEDIA_KINDS: [&str; 4] = ["images", "video", "audio", "media-other"];
pub const DOCUMENT_KINDS: [&str; 9] = [
    "word",
    "excel",
    "powerpoint",
    "writer",
    "calc",
    "impress",
    "pdf",
    "text",
    "documents-other",
];

/// File kind of a medium from its MIME type (`media km`), as `flown6_case::filetype` detects it
/// from the content. Unknown and empty is `media-other`. Same expression in
/// `web/src/adapter/sql.ts` (`KIND_EXPR`).
pub const KIND_EXPR: &str = "(CASE \
     WHEN km.mime LIKE 'image/%' THEN 'images' \
     WHEN km.mime LIKE 'video/%' THEN 'video' \
     WHEN km.mime LIKE 'audio/%' THEN 'audio' \
     WHEN km.mime = 'application/pdf' THEN 'pdf' \
     WHEN km.mime IN ('application/msword', 'application/vnd.openxmlformats-officedocument.wordprocessingml.document', 'application/rtf') THEN 'word' \
     WHEN km.mime IN ('application/vnd.ms-excel', 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet') THEN 'excel' \
     WHEN km.mime IN ('application/vnd.ms-powerpoint', 'application/vnd.openxmlformats-officedocument.presentationml.presentation') THEN 'powerpoint' \
     WHEN km.mime = 'application/vnd.oasis.opendocument.text' THEN 'writer' \
     WHEN km.mime = 'application/vnd.oasis.opendocument.spreadsheet' THEN 'calc' \
     WHEN km.mime = 'application/vnd.oasis.opendocument.presentation' THEN 'impress' \
     WHEN km.mime LIKE 'text/%' THEN 'text' \
     WHEN km.mime LIKE 'application/vnd.apple.%' THEN 'documents-other' \
     ELSE 'media-other' END)";

/// Records with a linked medium (`hasMedia=1`). For pages in list order (time index, checked
/// per row); counts use [`HAS_MEDIA_COUNT`].
pub const HAS_MEDIA: &str = "EXISTS (SELECT 1 FROM artifact_media am WHERE am.artifact_id = a.id)";
/// Same set as [`HAS_MEDIA`], starting from the links: for counting, SQLite then reads only
/// the (few) linked records instead of all.
pub const HAS_MEDIA_COUNT: &str = "a.id IN (SELECT am.artifact_id FROM artifact_media am)";

/// Records without a linked medium.
pub const NO_MEDIA: &str =
    "NOT EXISTS (SELECT 1 FROM artifact_media kam WHERE kam.artifact_id = a.id)";

/// Condition for `kind=<list>`: the record has a medium of one of the file kinds. In addition
/// - for `media-other` or `documents-other` the records of the category "media" or "documents"
///   without a linked medium (the file is missing in the image), so they do not drop out of the group;
/// - with `notes` the descriptions of the category "notes" (group "Documents" as a whole).
///
/// `None` if no known key is given.
pub fn kind_clause(list: &str, cat: &CaseCatalog) -> Option<(String, Vec<Value>)> {
    let wanted: Vec<&str> = list
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .collect();
    let has = |k: &str| wanted.contains(&k);
    let kinds: Vec<&str> = MEDIA_KINDS
        .iter()
        .chain(DOCUMENT_KINDS.iter())
        .copied()
        .filter(|k| has(k))
        .collect();
    let mut parts = vec![];
    let mut values = vec![];
    if !kinds.is_empty() {
        parts.push(format!(
            "a.id IN (SELECT kam.artifact_id FROM artifact_media kam JOIN media km ON km.sha256 = kam.media_sha256 WHERE {KIND_EXPR} IN ({}))",
            placeholders(kinds.len())
        ));
        values.extend(kinds.iter().map(|k| text(k)));
    }
    for (kind, category) in [("media-other", "media"), ("documents-other", "documents")] {
        if has(kind) {
            let (c, v) = in_list(
                "a.description_id",
                &cat.ids_where(|d| d.category() == category),
            );
            parts.push(format!("({c} AND {NO_MEDIA})"));
            values.extend(v);
        }
    }
    if has("notes") {
        let (c, v) = in_list(
            "a.description_id",
            &cat.ids_where(|d| d.category() == "notes"),
        );
        parts.push(c);
        values.extend(v);
    }
    (!parts.is_empty()).then(|| (format!("({})", parts.join(" OR ")), values))
}

/// ID ranges of the exhibits in the "Sources" filter (case index, ADR 0033); `None` if the filter
/// is missing or a source has no range.
pub fn source_id_ranges(p: &Params, cat: &CaseCatalog) -> Option<Vec<(i64, i64)>> {
    let names: Vec<&str> = get(p, "sources")?
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .collect();
    if names.is_empty()
        || cat
            .source_ranges
            .keys()
            .all(|k| names.contains(&k.as_str()))
    {
        return None;
    }
    names
        .iter()
        .map(|n| {
            cat.source_ranges
                .get(*n)
                .map(|r| r.artifacts.unwrap_or((1, 0)))
        })
        .collect()
}

/// WHERE clause for artifacts (`artifacts a JOIN source_files s`).
pub fn artifact_where(p: &Params, cat: &CaseCatalog, o: Opts) -> Sql {
    let mut w = Sql::default();
    // Clauses that hold for all records of a duplicate group alike (same description, same
    // file content, same exhibit): the representative chosen per filter ignores them.
    let mut same_in_group: Vec<String> = vec![];
    if o.scope
        && let Some(scope) = scope_ids(p, cat)
    {
        let (c, v) = in_list("a.description_id", &scope);
        same_in_group.push(c.clone());
        w.push(c, v);
    }
    if let Some(q) = get(p, "q").and_then(fts_query) {
        w.push_search(cat, q);
    }
    // Only records with a transcript of their voice message / a translation (ADR 0071).
    if let Some(what) = get(p, "enriched").filter(|w| matches!(*w, "transcript" | "translation")) {
        let c = if cat.enriched.load(std::sync::atomic::Ordering::Relaxed) {
            enriched_has(what)
        } else {
            "0".to_string()
        };
        w.push(c, vec![]);
    }
    // Only these rows (`ids=1,2,3`): the export of the rows selected in a table. The numbers go
    // into the statement itself; a selection may be larger than the limit of bound values.
    if let Some(list) = get(p, "ids") {
        let ids: Vec<String> = list
            .split(',')
            .filter_map(|x| x.trim().parse::<i64>().ok())
            .map(|n| n.to_string())
            .collect();
        if ids.is_empty() {
            w.push("0", vec![]);
        } else {
            w.push(format!("a.id IN ({})", ids.join(",")), vec![]);
        }
    }
    if get(p, "errors") == Some("only") {
        if let Some((c, v)) = few_descs(cat, |(_, errors, _)| *errors) {
            w.push(c, v);
        }
        w.push("a.error IS NOT NULL", vec![]);
    }
    match get(p, "deleted") {
        Some("only") => {
            if let Some((c, v)) = few_descs(cat, |(_, _, deleted)| deleted.unwrap_or(i64::MAX)) {
                w.push(c, v);
            }
            w.push(DELETED, vec![]);
        }
        Some("exclude") => w.push(format!("NOT {DELETED}"), vec![]),
        _ => {}
    }
    if let Some(mode) = carved_mode(p) {
        match carved_index(cat) {
            // Via the ID ranges of the carved artifacts (no full scan); same result.
            Some(ix) => {
                if let Some(c) = ix.clause(mode, o.events) {
                    w.push(c, vec![]);
                }
            }
            None => w.push(
                match mode {
                    Mode::Only => CARVED.to_string(),
                    Mode::Exclude => format!("NOT {CARVED}"),
                    Mode::NoFragments => format!("NOT {CARVED_FRAGMENT}"),
                },
                vec![],
            ),
        }
    }
    if get(p, "dedupe") == Some("1") {
        match &cat.dup_descs {
            None => w.push(DEDUPE_LIVE, vec![]),
            // Only if the scope has duplicates: otherwise the fast paths via the counters remain.
            Some(set) => {
                let any = match o.scope.then(|| scope_ids(p, cat)).flatten() {
                    Some(ids) => ids.iter().any(|d| set.contains(d)),
                    None => !set.is_empty(),
                };
                if any {
                    w.push(
                        if o.events && cat.dup_groups {
                            DEDUPE_EVENTS
                        } else {
                            DEDUPE
                        },
                        vec![],
                    );
                }
            }
        }
    }
    if get(p, "timed") == Some("1") {
        w.push("a.ts IS NOT NULL", vec![]);
    }
    if get(p, "hasMedia") == Some("1") {
        w.push(HAS_MEDIA, vec![]);
    }
    if let Some(list) = get(p, "kind") {
        match kind_clause(list, cat) {
            Some((c, v)) => {
                same_in_group.push(c.clone());
                w.push(c, v)
            }
            // Unknown file kind: nothing matches (instead of silently skipping the filter).
            None => w.push("0", vec![]),
        }
    }
    // Not trimmed like other parameters: a thread value is an exact key, and in a merged case
    // a conversation without thread value is `<exhibit> · ` (trailing space).
    if let Some(t) = p
        .get("thread")
        .map(String::as_str)
        .filter(|t| !t.is_empty())
    {
        // `<description>|<thread>`: messages of a conversation.
        let (d, thread) = t.split_once('|').unwrap_or((t, ""));
        let path = cat.get(d).and_then(|e| e.chat()).map(|c| jpath(&c.thread));
        match path {
            Some(_) if cat.derived => w.push(
                "a.id IN (SELECT tm.artifact_id FROM thread_messages tm JOIN threads th ON th.id = tm.thread_id \
                 WHERE th.description_id = ? AND th.thread = ?)",
                vec![text(d), text(thread)],
            ),
            Some(path) => w.push(
                "a.description_id = ? AND coalesce(CAST(json_extract(a.data, ?) AS TEXT), '') = ?",
                vec![text(d), text(&path), text(thread)],
            ),
            None => w.push("0", vec![]),
        }
    }
    if o.range {
        if let Some(from) = ms(p, "from") {
            w.push(
                "a.ts >= ?",
                vec![Value::Integer(from.saturating_mul(1_000_000))],
            );
        }
        if let Some(to) = ms(p, "to") {
            w.push(
                "a.ts < ?",
                vec![Value::Integer(to.saturating_mul(1_000_000))],
            );
        }
    }
    artifact_annotation_filters(&mut w, p);
    list_filters(&mut w, p, cat);
    if o.columns {
        let mut keys: Vec<&String> = p.keys().filter(|k| k.starts_with("f.")).collect();
        keys.sort();
        for k in keys {
            if let (Some(key), Some(v)) = (k.strip_prefix("f."), p.get(k)) {
                column_filter(&mut w, cat, key, v, o.events);
            }
        }
    }
    // Last: the clause repeats all other filters for the other views of the same file.
    if get(p, "fileOnce") == Some("1")
        && o.scope
        && scope_ids(p, cat).is_none()
        && let Some((c, v)) = file_once(&w, cat)
    {
        w.push(c, v);
    }
    // Sources of a merged case (`flowN6 merge`): path under `<source>/`. After "Each file
    // once" like the folder filter: an exhibit holds for all views of a file alike.
    if let Some(list) = get(p, "sources") {
        let names: Vec<&str> = list
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .collect();
        // All exhibits selected: no filter.
        let all = !cat.source_ranges.is_empty()
            && cat
                .source_ranges
                .keys()
                .all(|k| names.contains(&k.as_str()));
        if !names.is_empty() && !all {
            // Case index: ID range per exhibit; otherwise via the path.
            let mut parts = vec![];
            let mut values = vec![];
            // Large selection: `+` – the planner then reads the time index in list order and checks
            // the ID there instead of fetching and sorting the whole range. Small selection
            // (at most a twentieth of the case): directly via the ID range, otherwise it would read the
            // time index of all records for a few hundred hits.
            let size = |r: Option<(i64, i64)>| r.map_or(0, |(lo, hi)| hi - lo + 1);
            let total: i64 = cat.source_ranges.values().map(|r| size(r.artifacts)).sum();
            let chosen: i64 = names
                .iter()
                .filter_map(|n| cat.source_ranges.get(*n))
                .map(|r| size(r.artifacts))
                .sum();
            let small = chosen.saturating_mul(20) <= total;
            for n in &names {
                match cat.source_ranges.get(*n).map(|r| r.artifacts) {
                    Some(Some((lo, hi))) => {
                        parts.push(if small {
                            "(a.id BETWEEN ? AND ?)"
                        } else {
                            "(+a.id BETWEEN ? AND ?)"
                        });
                        values.extend([Value::Integer(lo), Value::Integer(hi)]);
                        // Timeline: events via `events_field` (time field, record) instead of
                        // via the time axis of all events.
                        if small && o.events {
                            parts.pop();
                            parts.push(
                                "(a.id BETWEEN ? AND ? AND e.f IN (SELECT f FROM event_field_parts \
                                 WHERE min_id <= ? AND max_id >= ?) AND e.artifact_id BETWEEN ? AND ?)",
                            );
                            values.extend([
                                Value::Integer(hi),
                                Value::Integer(lo),
                                Value::Integer(lo),
                                Value::Integer(hi),
                            ]);
                        }
                    }
                    Some(None) => parts.push("0"),
                    None => {
                        parts.push("(s.path >= ? AND s.path < ?)");
                        values.extend([text(&format!("{n}/")), text(&format!("{n}0"))]);
                    }
                }
            }
            let c = format!("({})", parts.join(" OR "));
            same_in_group.push(c.clone());
            w.push(c, values);
        }
    }
    // Folder filter (ADR 0069): records read from files in or below the chosen folders. After
    // "Each file once": it holds or fails for all views of a file alike, so that clause need not
    // repeat it (and stays precomputed).
    crate::folders::push_clause(&mut w, p, cat, "a.id", Some("a.source_file_id"), o.events);
    if !o.events && cat.dup_groups {
        dedupe_per_filter(&mut w, &same_in_group);
    }
    w
}

/// "Merge duplicates" with filters (ADR 0072): a record of a duplicate group stays if no record
/// ranked before it in its group (`dup_groups.ord`) also satisfies the filters. So the
/// representative is the best-ranked record that matches – a search for a path in "Downloads"
/// shows the copy there even if the regular file elsewhere comes first. Without filters
/// (or only with clauses that hold for the whole group) the precomputed [`DEDUPE`] stays, with
/// its fast paths via the counters. "Each file once" asks the same of the other views of a file:
/// its copy of [`DEDUPE`] is replaced likewise, otherwise a view that stays here would not count
/// there, and the file showed twice.
fn dedupe_per_filter(w: &mut Sql, same_in_group: &[String]) {
    let Some(at) = w.clauses.iter().position(|c| c == DEDUPE) else {
        return;
    };
    // Values of the clauses in order: find the slice of each clause.
    let mut slices = Vec::with_capacity(w.clauses.len());
    let mut i = 0;
    for c in &w.clauses {
        let n = c.matches('?').count();
        slices.push((i, n));
        i += n;
    }
    if i != w.values.len() {
        // Placeholders that cannot be counted (e.g. `?` in a literal): keep the precomputed clause.
        return;
    }
    let others: Vec<usize> = (0..w.clauses.len())
        .filter(|&k| {
            k != at && !same_in_group.contains(&w.clauses[k]) && !is_file_once(&w.clauses[k])
        })
        .collect();
    if others.is_empty() {
        return;
    }
    let mut cond = String::new();
    let mut values = vec![];
    for &k in &others {
        let c = rename_alias(&rename_alias(&w.clauses[k], "a", "b"), "s", "bs");
        cond.push_str(" AND (");
        cond.push_str(&c);
        cond.push(')');
        let (from, n) = slices[k];
        values.extend(w.values[from..from + n].iter().cloned());
    }
    let join = if refs(&cond, "bs") {
        " JOIN source_files bs ON bs.id = b.source_file_id"
    } else {
        ""
    };
    let clause = |alias: &str| {
        format!(
            "{DEDUPE_PER_FILTER} JOIN artifacts b ON b.id = dgb.artifact_id{join} WHERE dg.artifact_id = {alias}.id{cond})"
        )
    };
    let plain = rename_alias(DEDUPE, "a", "fo");
    if let Some(k) = w.clauses.iter().position(|c| is_file_once(c))
        && let Some(i) = w.clauses[k].find(&plain)
    {
        // Its values go where its placeholders are.
        let pos = slices[k].0 + w.clauses[k][..i].matches('?').count();
        w.values.splice(pos..pos, values.iter().cloned());
        w.clauses[k].replace_range(i..i + plain.len(), &clause("fo"));
    }
    w.clauses.remove(at);
    w.clauses.push(clause("a"));
    w.values.extend(values);
}

/// Rank of a description whose record is the file itself (`source.kind: file`), for
/// `fileOnce`; `None` for all others (rows of a database etc. are never merged).
/// Smaller = preferred: app-specific (recycle bin) before media/documents before the hints
/// (hidden, wrong extension) before the timestamps. Same rule in `web/src/adapter/sql.ts`.
pub fn file_rank(e: &crate::catalog::DescEntry) -> Option<u8> {
    e.parsed.as_ref()?.file_rank()
}

/// The clause of [`file_once`] (precomputed or live)?
pub fn is_file_once(c: &str) -> bool {
    c.contains("FROM file_once fz") || c.contains("fo.source_ref = a.source_ref")
}

/// Replaces the table alias `from.` with `to.` (boundary as in [`refs`]).
fn rename_alias(sql: &str, from: &str, to: &str) -> String {
    let pat = format!("{from}.");
    let mut out = String::with_capacity(sql.len());
    let mut last = 0;
    for (i, _) in sql.match_indices(&pat) {
        let free = sql[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
        if free {
            out.push_str(&sql[last..i]);
            out.push_str(to);
            out.push('.');
            last = i + pat.len();
        }
    }
    out.push_str(&sql[last..]);
    out
}

/// Each file once (`fileOnce=1`): if several descriptions see the same file as a whole (same
/// source file, same `source_ref`), e.g. "Media" and "Recycle bin" or "Timestamps", only
/// the record with the smallest [`file_rank`] (then the smallest ID) that also satisfies the other
/// clauses `w` remains. So no hit is lost that only one view has. The other
/// locations are shown in the detail view (copies, ADR 0019).
pub fn file_once(w: &Sql, cat: &CaseCatalog) -> Option<(String, Vec<Value>)> {
    // Only descriptions with records (if known): each further one costs a lookup in
    // `segments` per checked record.
    if cat.descs.iter().filter(|e| file_rank(e).is_some()).count() < 2 {
        return None;
    }
    // Without further filters (at most "merge duplicates"): precomputed, one key per
    // row instead of the subquery over all views of the same file.
    if cat.file_once_table && w.clauses.iter().all(|c| c == DEDUPE) {
        let bit = if w.clauses.is_empty() { 1 } else { 2 };
        return Some((
            format!(
                "NOT EXISTS (SELECT 1 FROM file_once fz WHERE fz.artifact_id = a.id AND fz.mask & {bit})"
            ),
            vec![],
        ));
    }
    let ranked: Vec<(&str, u8)> = cat
        .descs
        .iter()
        .filter(|e| cat.used.as_ref().is_none_or(|u| u.contains(&e.id)))
        .filter_map(|e| file_rank(e).map(|r| (e.id.as_str(), r)))
        .collect();
    if ranked.is_empty() {
        return None;
    }
    let ids: Vec<String> = ranked.iter().map(|(id, _)| id.to_string()).collect();
    let rank = |alias: &str| {
        let mut s = format!("(CASE {alias}.description_id");
        for (id, r) in &ranked {
            s.push_str(&format!(" WHEN '{}' THEN {r}", id.replace('\'', "''")));
        }
        s.push_str(" END)");
        s
    };
    // `+fo.id IN (…)`: SQLite finds the other views of the same file via `segments` (few
    // rows); without `+` it would take the ID list (e.g. all full-text hits) as the driver and check
    // it fully for each record (with 18 000 hits 80 s instead of milliseconds).
    let others: Vec<String> = w
        .clauses
        .iter()
        .map(|c| {
            format!(
                "({})",
                rename_alias(&rename_alias(c, "a", "fo"), "s", "fos")
                    .replace("+fo.id IN (", "fo.id IN (")
                    .replace("fo.id IN (", "+fo.id IN (")
            )
        })
        .collect();
    let join = if others.iter().any(|c| refs(c, "fos")) {
        " JOIN source_files fos ON fos.id = fo.source_file_id"
    } else {
        ""
    };
    // Derived structures: the views of the same file via `segments` (primary key
    // description + source file), otherwise directly in `artifacts`.
    let from = if cat.derived {
        format!(
            "segments fg JOIN artifacts fo ON fo.id BETWEEN fg.min_id AND fg.max_id{join} \
             WHERE fg.description_id IN ({p}) AND fg.source_file_id = a.source_file_id",
            p = placeholders(ids.len())
        )
    } else {
        format!(
            "artifacts fo{join} WHERE fo.description_id IN ({p}) AND fo.source_file_id = a.source_file_id",
            p = placeholders(ids.len())
        )
    };
    let (ra, rf) = (rank("a"), rank("fo"));
    let mut sql = format!(
        "NOT (a.description_id IN ({p}) AND EXISTS (SELECT 1 FROM {from} \
         AND fo.source_file_id = a.source_file_id AND fo.source_ref = a.source_ref AND fo.id <> a.id \
         AND ({rf} < {ra} OR ({rf} = {ra} AND fo.id < a.id))",
        p = placeholders(ids.len())
    );
    for c in &others {
        sql.push_str(" AND ");
        sql.push_str(c);
    }
    sql.push_str("))");
    let mut values: Vec<Value> = ids.iter().map(|s| text(s)).collect();
    values.extend(ids.iter().map(|s| text(s)));
    values.extend(w.values.iter().cloned());
    Some((sql, values))
}

/// Order of the descriptions by displayed title (column "Type"), as an SQL expression with
/// a rank per `description_id`. Identical in `web/src/adapter/sql.ts` (`titleRank`).
fn title_rank(cat: &CaseCatalog) -> String {
    // Only descriptions with artifacts (if known): the expression runs per row, and a
    // catalog has hundreds of descriptions, a case usually a few dozen. The order of the
    // existing ones stays the same.
    let mut ds: Vec<(String, &str)> = cat
        .descs
        .iter()
        .filter(|d| cat.used.as_ref().is_none_or(|u| u.contains(&d.id)))
        .map(|d| (d.title().to_lowercase(), d.id.as_str()))
        .collect();
    ds.sort();
    if ds.is_empty() {
        return "0".into();
    }
    let mut s = String::from("CASE a.description_id");
    for (i, (_, id)) in ds.iter().enumerate() {
        s.push_str(&format!(" WHEN '{}' THEN {i}", id.replace('\'', "''")));
    }
    s.push_str(&format!(" ELSE {} END", ds.len()));
    s
}

/// Requested sorting: (column, descending). The column "Content" (`summary`) is filter-only
/// (decision R2): its stored form is the raw JSON (field order and names), not the shown
/// summary, so a sort on it would mislead; `sort=summary.*` keeps the default order until a
/// stored summary column exists.
pub fn sort_key(p: &Params) -> Option<(&str, bool)> {
    let sort = get(p, "sort")?;
    let (key, dir) = sort.rsplit_once('.').unwrap_or((sort, "asc"));
    (key != "summary").then_some((key, dir.eq_ignore_ascii_case("desc")))
}

/// ORDER BY for artifacts or timeline events of the live query (`events`: time = `e.t`).
/// Without sorting "time descending, ID descending": empty times are at the bottom in SQLite anyway
/// (NULL is smaller than any number), so the index `artifacts_ts` serves the order.
pub fn order_by(p: &Params, events: bool, cat: &CaseCatalog) -> (String, Vec<Value>) {
    let tie = if events {
        "e.id DESC, e.field"
    } else {
        "a.id DESC"
    };
    if let Some((key, desc)) = sort_key(p) {
        let dir = if desc { "DESC" } else { "ASC" };
        if !events && key == "ts" && desc {
            return (format!("a.ts DESC, {tie}"), vec![]);
        }
        // Time ascending is the exact mirror of the default order within the timed and the
        // untimed block (empty times stay last), so deep pages can use its seek anchors.
        if !events && key == "ts" {
            return ("a.ts IS NULL, a.ts ASC, a.id ASC".into(), vec![]);
        }
        let col = if events && key == "ts" {
            Some(("e.t".to_string(), vec![]))
        } else if events && key == "field" {
            Some((field_label_expr(cat), vec![]))
        } else if key == "description" {
            Some((title_rank(cat), vec![]))
        } else {
            column(key)
        };
        if let Some((expr, vals)) = col {
            // Empty values last in both directions, text case-insensitive
            // (canonical-data-layer §6); NOCASE only affects text, numbers stay numeric.
            let mut values = vals.clone();
            values.extend(vals.iter().cloned());
            values.extend(vals);
            return (
                format!("({expr} IS NULL OR {expr} = ''), {expr} COLLATE NOCASE {dir}, {tie}"),
                values,
            );
        }
    }
    if events {
        (format!("e.t DESC, {tie}"), vec![])
    } else {
        (format!("a.ts DESC, {tie}"), vec![])
    }
}

/// Descriptions by displayed title (column "Type"), like [`title_rank`].
pub fn title_order(cat: &CaseCatalog) -> Vec<String> {
    let mut ds: Vec<(String, &str)> = cat
        .descs
        .iter()
        .map(|d| (d.title().to_lowercase(), d.id.as_str()))
        .collect();
    ds.sort();
    ds.into_iter().map(|(_, id)| id.to_string()).collect()
}

pub fn paging(p: &Params, default_limit: i64) -> (i64, i64) {
    let offset = get(p, "offset")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0i64)
        .max(0);
    let limit = get(p, "limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_limit)
        .clamp(1, 5000);
    (offset, limit)
}

// ------------------------------------------------------------------ Conversations

/// Subquery `t` with one row per conversation (description with `views.chat` × thread value)
/// and the outer filters on it.
pub struct ThreadSql {
    pub from: String,
    pub from_values: Vec<Value>,
    pub filter: Sql,
}

/// Path of the source file of the first message (column "Path in image").
pub const THREAD_PATH: &str = "(SELECT s.path FROM artifacts x JOIN source_files s ON s.id = x.source_file_id WHERE x.id = t.first_id)";
/// First and last participant in sort order (column "Participants").
pub const THREAD_PARTICIPANT: &str = "coalesce(min(t.ps, t.pr), t.ps, t.pr)";
pub const THREAD_PARTICIPANT_LAST: &str = "coalesce(max(t.ps2, t.pr2), t.ps2, t.pr2)";

pub fn thread_target() -> &'static str {
    "('t:' || t.d || '|' || t.thread)"
}

/// Column expression "Path in image" of a conversation.
pub fn thread_path(cat: &CaseCatalog) -> &'static str {
    if cat.derived { "t.path" } else { THREAD_PATH }
}

pub fn thread_query(p: &Params, cat: &CaseCatalog, with_filters: bool) -> ThreadSql {
    if cat.derived {
        return thread_query_derived(p, cat, with_filters);
    }
    let scope = scope_ids(p, cat);
    let fts = if with_filters {
        get(p, "q").and_then(fts_query)
    } else {
        None
    };
    let participants = if with_filters {
        get(p, "f.participants")
    } else {
        None
    };
    // A word that is a field name counts only in the values, as in the record search (G4).
    let check = fts.as_ref().is_some_and(|q| values_check(cat, q));
    let mut parts = vec![];
    let mut values = vec![];
    for d in &cat.descs {
        let Some(chat) = d.chat() else { continue };
        if scope.as_ref().is_some_and(|s| !s.contains(&d.id)) {
            continue;
        }
        let mut sql = String::from(
            "SELECT ? AS d, coalesce(CAST(json_extract(a.data, ?) AS TEXT), '') AS thread, max(a.ts) AS last_ts, count(*) AS n, \
             sum((SELECT count(*) FROM artifact_media am WHERE am.artifact_id = a.id)) AS att, min(a.id) AS first_id, ",
        );
        values.push(text(&d.id));
        values.push(text(&jpath(&chat.thread)));
        match &fts {
            Some(q) if check => {
                sql.push_str(&format!("max(a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?) AND {VALUES_CHECK}) AS hit, "));
                values.extend([text(q), text(q)]);
            }
            Some(q) => {
                sql.push_str("max(a.id IN (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?)) AS hit, ");
                values.push(text(q));
            }
            None => sql.push_str("1 AS hit, "),
        }
        // Participants are senders and recipients (like `participants` in the API).
        match (participants, &chat.recipient) {
            (Some(v), Some(r)) => {
                sql.push_str(
                    "max(CAST(json_extract(a.data, ?) AS TEXT) LIKE ? ESCAPE '\\' OR CAST(json_extract(a.data, ?) AS TEXT) LIKE ? ESCAPE '\\') AS pmatch, ",
                );
                values.push(text(&jpath(&chat.sender)));
                values.push(like_value(v));
                values.push(text(&jpath(r)));
                values.push(like_value(v));
            }
            (Some(v), None) => {
                sql.push_str(
                    "max(CAST(json_extract(a.data, ?) AS TEXT) LIKE ? ESCAPE '\\') AS pmatch, ",
                );
                values.push(text(&jpath(&chat.sender)));
                values.push(like_value(v));
            }
            (None, _) => sql.push_str("1 AS pmatch, "),
        }
        // Smallest and largest sender/recipient: sort key of the participants column (the
        // list is sorted; with up to two participants the order is thus exact).
        sql.push_str(
            "min(CAST(json_extract(a.data, ?) AS TEXT)) AS ps, max(CAST(json_extract(a.data, ?) AS TEXT)) AS ps2, ",
        );
        values.push(text(&jpath(&chat.sender)));
        values.push(text(&jpath(&chat.sender)));
        match &chat.recipient {
            Some(r) => {
                sql.push_str("min(CAST(json_extract(a.data, ?) AS TEXT)) AS pr, max(CAST(json_extract(a.data, ?) AS TEXT)) AS pr2 ");
                values.push(text(&jpath(r)));
                values.push(text(&jpath(r)));
            }
            None => sql.push_str("NULL AS pr, NULL AS pr2 "),
        }
        sql.push_str("FROM artifacts a WHERE a.description_id = ? GROUP BY 2");
        values.push(text(&d.id));
        parts.push(sql);
    }
    if parts.is_empty() {
        parts.push("SELECT NULL AS d, NULL AS thread, NULL AS last_ts, 0 AS n, 0 AS att, NULL AS first_id, 0 AS hit, 0 AS pmatch, NULL AS ps, NULL AS ps2, NULL AS pr, NULL AS pr2 WHERE 0".into());
    }
    let from = format!("({}) t", parts.join(" UNION ALL "));
    let mut w = Sql::default();
    if with_filters {
        if fts.is_some() {
            w.push("t.hit = 1", vec![]);
        }
        if participants.is_some() {
            w.push("t.pmatch = 1", vec![]);
        }
        thread_filters(&mut w, p, cat);
    }
    ThreadSql {
        from,
        from_values: values,
        filter: w,
    }
}

/// Conversations with a message whose values match the full text, for a word that is also a field
/// name ([`values_check`]); values: the expression twice. It reads the data of every full-text hit
/// (a field name: nearly all messages), so the server computes the set once, split over several
/// connections, and puts it in place of this clause.
pub const THREAD_HITS_CHECKED: &str = "t.id IN (SELECT tm.thread_id FROM thread_messages tm WHERE tm.artifact_id IN \
     (SELECT fa.id FROM artifacts fa WHERE fa.id IN (SELECT rowid FROM artifacts_fts \
     WHERE artifacts_fts MATCH ?) AND flown6_values_match(fa.data, ?)))";

/// Conversations from the table `threads` (schema 5). Same columns as the live query,
/// plus `id`, `path`, `sha256` and `participants`.
fn thread_query_derived(p: &Params, cat: &CaseCatalog, with_filters: bool) -> ThreadSql {
    let mut inner = String::from(
        "SELECT th.id, th.description_id AS d, th.thread, th.last_ts, th.n, th.att, th.first_id, th.path, th.sha256, \
         th.ps, th.ps2, th.pr, th.pr2, th.participants FROM threads th",
    );
    let mut values = vec![];
    if let Some(scope) = scope_ids(p, cat) {
        let (c, v) = in_list("th.description_id", &scope);
        inner.push_str(&format!(" WHERE {c}"));
        values = v;
    }
    let mut w = Sql::default();
    if with_filters {
        if let Some(q) = get(p, "q").and_then(fts_query) {
            // A word that is a field name counts only in the values, as in the record search (G4).
            let (hits, n) = if values_check(cat, &q) {
                (THREAD_HITS_CHECKED, 2)
            } else {
                (
                    "t.id IN (SELECT tm.thread_id FROM thread_messages tm WHERE tm.artifact_id IN \
                     (SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH ?))",
                    1,
                )
            };
            if cat.enriched.load(std::sync::atomic::Ordering::Relaxed) {
                // Also messages whose voice message or translation matches (ADR 0071).
                w.push(
                    format!(
                        "({hits} OR t.id IN (SELECT tm.thread_id FROM thread_messages tm WHERE tm.artifact_id IN \
                         (SELECT a.id FROM artifacts a WHERE {})))",
                        enriched_search()
                    ),
                    vec![Value::Text(q); n + flown6_case::enrich::SEARCH_PARAMS],
                );
            } else {
                w.push(hits.to_string(), vec![Value::Text(q); n]);
            }
        }
        if let Some(v) = get(p, "f.participants") {
            w.push(
                "t.id IN (SELECT tp.thread_id FROM thread_participants tp WHERE tp.name LIKE ? ESCAPE '\\')",
                vec![like_value(v)],
            );
        }
        thread_filters(&mut w, p, cat);
    }
    ThreadSql {
        from: format!("({inner}) t"),
        from_values: values,
        filter: w,
    }
}

/// Filter on conversations except full text and participants (both paths the same).
fn thread_filters(w: &mut Sql, p: &Params, cat: &CaseCatalog) {
    if let Some(from) = ms(p, "from") {
        w.push(
            "t.last_ts >= ?",
            vec![Value::Integer(from.saturating_mul(1_000_000))],
        );
    }
    if let Some(to) = ms(p, "to") {
        w.push(
            "t.last_ts < ?",
            vec![Value::Integer(to.saturating_mul(1_000_000))],
        );
    }
    annotation_filters(w, p, thread_target());
    // Sources of a merged case: via the path of the conversation (as for records).
    let sources: Vec<&str> = get(p, "sources")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let all = !cat.source_ranges.is_empty()
        && cat
            .source_ranges
            .keys()
            .all(|k| sources.contains(&k.as_str()));
    if !sources.is_empty() && !all {
        let path = thread_path(cat);
        let mut parts = vec![];
        let mut values = vec![];
        for n in &sources {
            // Case index: ID range of the conversations per exhibit (only `threads` with `id`).
            match cat
                .source_ranges
                .get(*n)
                .filter(|_| cat.derived)
                .map(|r| r.threads)
            {
                Some(Some((lo, hi))) => {
                    parts.push("(t.id BETWEEN ? AND ?)".to_string());
                    values.extend([Value::Integer(lo), Value::Integer(hi)]);
                }
                Some(None) => parts.push("0".to_string()),
                None => {
                    parts.push(format!("({path} >= ? AND {path} < ?)"));
                    values.extend([text(&format!("{n}/")), text(&format!("{n}0"))]);
                }
            }
        }
        w.push(format!("({})", parts.join(" OR ")), values);
    }
    // Folder filter (ADR 0069): via the first message of the conversation.
    crate::folders::push_clause(
        w,
        p,
        cat,
        "t.first_id",
        Some("(SELECT fx.source_file_id FROM artifacts fx WHERE fx.id = t.first_id)"),
        false,
    );
    let mut keys: Vec<&String> = p.keys().filter(|k| k.starts_with("f.")).collect();
    keys.sort();
    for k in keys {
        let value = p.get(k).map(|v| v.trim()).unwrap_or("");
        if value.is_empty() {
            continue;
        }
        match k.as_str() {
            "f.lastActivity" => {
                if let Some((a, b)) = parse_range(value) {
                    w.push(
                        "(t.last_ts >= ? AND t.last_ts < ?)",
                        vec![
                            Value::Integer(a.saturating_mul(1_000_000)),
                            Value::Integer(b.saturating_mul(1_000_000)),
                        ],
                    );
                }
            }
            "f.title" => w.push("t.thread LIKE ? ESCAPE '\\'", vec![like_value(value)]),
            "f.messageCount" => w.push(
                "CAST(t.n AS TEXT) LIKE ? ESCAPE '\\'",
                vec![like_value(value)],
            ),
            "f.attachmentCount" => w.push(
                "CAST(t.att AS TEXT) LIKE ? ESCAPE '\\'",
                vec![like_value(value)],
            ),
            "f.description" => {
                let (c, v) = in_list("t.d", &description_match(cat, value));
                w.push(c, v);
            }
            "f.path" => w.push(
                format!("{} LIKE ? ESCAPE '\\'", thread_path(cat)),
                vec![like_value(value)],
            ),
            _ => {}
        }
    }
}

pub fn thread_order(p: &Params, cat: &CaseCatalog) -> String {
    let tie = "t.d, t.thread";
    if let Some(sort) = get(p, "sort") {
        let (key, dir) = sort.rsplit_once('.').unwrap_or((sort, "asc"));
        let dir = if dir.eq_ignore_ascii_case("desc") {
            "DESC"
        } else {
            "ASC"
        };
        let expr = match key {
            "lastActivity" => Some("t.last_ts"),
            "title" => Some("t.thread"),
            "messageCount" => Some("t.n"),
            "attachmentCount" => Some("t.att"),
            "description" => Some("t.d"),
            "participants" => {
                return format!(
                    "{THREAD_PARTICIPANT} IS NULL, {THREAD_PARTICIPANT} COLLATE NOCASE {dir}, {THREAD_PARTICIPANT_LAST} COLLATE NOCASE {dir}, {tie}"
                );
            }
            "path" => Some(thread_path(cat)),
            _ => None,
        };
        if let Some(e) = expr {
            return format!("({e} IS NULL OR {e} = ''), {e} COLLATE NOCASE {dir}, {tie}");
        }
    }
    // NULL is at the bottom in descending order anyway; so `threads_last` serves the order.
    format!("t.last_ts DESC, {tie}")
}

// ------------------------------------------------------------------ Timeline events

/// Subquery `e(id, field, t)`: one event per artifact and datetime field of the timeline
/// (`t` in milliseconds). The primary field comes from `artifacts.ts`, the others from `data`.
pub fn events_union(p: &Params, cat: &CaseCatalog) -> (String, Vec<Value>) {
    let scope = scope_ids(p, cat);
    let w = artifact_where(
        p,
        cat,
        Opts {
            scope: false,
            range: false,
            columns: true,
            events: true,
        },
    );
    let wsql = w.sql();
    let mut parts = vec![];
    let mut values = vec![];
    for d in &cat.descs {
        if scope.as_ref().is_some_and(|s| !s.contains(&d.id)) {
            continue;
        }
        let primary = d.primary_time();
        for f in d.timeline_fields() {
            if primary.as_deref() == Some(f.as_str()) {
                parts.push(format!(
                    "SELECT a.id AS id, ? AS field, a.ts / 1000000 AS t FROM artifacts a JOIN source_files s ON s.id = a.source_file_id \
                     WHERE a.description_id = ? AND a.ts IS NOT NULL AND {wsql}"
                ));
                values.push(text(&f));
                values.push(text(&d.id));
            } else {
                parts.push(format!(
                    "SELECT a.id AS id, ? AS field, CAST(round((julianday(json_extract(a.data, ?)) - 2440587.5) * 86400000.0) AS INTEGER) AS t \
                     FROM artifacts a JOIN source_files s ON s.id = a.source_file_id \
                     WHERE a.description_id = ? AND julianday(json_extract(a.data, ?)) IS NOT NULL AND {wsql}"
                ));
                values.push(text(&f));
                values.push(text(&jpath(&f)));
                values.push(text(&d.id));
                values.push(text(&jpath(&f)));
            }
            values.extend(w.values.iter().cloned());
        }
    }
    if parts.is_empty() {
        parts.push("SELECT NULL AS id, NULL AS field, NULL AS t WHERE 0".into());
    }
    (format!("({}) e", parts.join(" UNION ALL ")), values)
}

/// Displayed label of the time field of an event (column "Time field"): the `label` from the
/// description, otherwise the field name. Filtering and sorting thus work on what is
/// visible. Identical in `web/src/adapter/sql.ts` (`fieldLabelExpr`).
pub fn field_label_expr(cat: &CaseCatalog) -> String {
    let mut pairs: Vec<(String, String)> = vec![];
    for d in &cat.descs {
        let Some(parsed) = d.parsed.as_ref() else {
            continue;
        };
        for f in d.timeline_fields() {
            if let Some(label) = parsed.fields.get(&f).and_then(|x| x.label.clone()) {
                pairs.push((format!("{}|{}", d.id, f), label));
            }
        }
    }
    if pairs.is_empty() {
        return "e.field".into();
    }
    pairs.sort();
    let q = |s: &str| s.replace('\'', "''");
    let mut s = String::from(
        "(CASE (SELECT x.description_id FROM artifacts x WHERE x.id = e.id) || '|' || e.field",
    );
    for (k, l) in &pairs {
        s.push_str(&format!(" WHEN '{}' THEN '{}'", q(k), q(l)));
    }
    s.push_str(" ELSE e.field END)");
    s
}

/// Time filter on events: `from`/`to`, `f.ts=@a..b` and the label filter `f.field`.
pub fn events_range(p: &Params, cat: &CaseCatalog) -> Sql {
    let mut w = Sql::default();
    if let Some(from) = ms(p, "from") {
        w.push("e.t >= ?", vec![Value::Integer(from)]);
    }
    if let Some(to) = ms(p, "to") {
        w.push("e.t < ?", vec![Value::Integer(to)]);
    }
    if let Some((a, b)) = get(p, "f.ts").and_then(parse_range) {
        w.push(
            "(e.t >= ? AND e.t < ?)",
            vec![Value::Integer(a), Value::Integer(b)],
        );
    }
    if let Some(v) = get(p, "f.field") {
        w.push(
            format!("{} LIKE ? ESCAPE '\\'", field_label_expr(cat)),
            vec![like_value(v)],
        );
    }
    w
}

// ------------------------------------------------------------------ Events from `events` (schema 5)

/// Events from the table `events` with the same filters as [`events_union`] (+
/// [`events_range`] if `with_range`; `f.field` only with `with_field`). `artifacts` is the
/// WHERE part on artifacts; if it is empty, the query needs no access to `artifacts`.
pub struct EventsSql {
    pub events: Sql,
    pub artifacts: Sql,
}

impl EventsSql {
    pub fn simple(&self) -> bool {
        self.artifacts.clauses.is_empty()
    }

    /// FROM and WHERE (values in order); `extra` (e.g. ORDER BY) counts for the joins too.
    /// "Merge duplicates" is checked on the event itself ([`dedupe_on_events`]): the default of
    /// the timeline then needs no join with `artifacts`, and the few duplicates are looked up
    /// once per query instead of once per event.
    pub fn from_where(&self, extra: &str) -> (String, String, Vec<Value>) {
        let (moved, rest): (Vec<&String>, Vec<&String>) =
            self.artifacts.clauses.iter().partition(|c| is_dedupe(c));
        let rest_sql = Sql {
            clauses: rest.iter().map(|c| (*c).clone()).collect(),
            values: vec![],
        };
        let a = format!("{} {extra}", rest_sql.sql());
        let from = if rest.is_empty() && !refs(extra, "a") && !refs(extra, "s") {
            "events e"
        } else if refs(&a, "s") {
            "events e JOIN artifacts a ON a.id = e.artifact_id JOIN source_files s ON s.id = a.source_file_id"
        } else {
            "events e JOIN artifacts a ON a.id = e.artifact_id"
        };
        let mut w = Sql::default();
        w.clauses.extend(self.events.clauses.iter().cloned());
        w.values.extend(self.events.values.iter().cloned());
        // The dedupe clauses bind no values: the artifacts' values stay in order.
        w.clauses
            .extend(moved.iter().map(|c| dedupe_on_events(c).to_string()));
        w.clauses.extend(rest.iter().map(|c| (*c).clone()));
        w.values.extend(self.artifacts.values.iter().cloned());
        (from.to_string(), w.sql(), w.values)
    }
}

/// "Merge duplicates" ([`DEDUPE`], [`DEDUPE_EVENTS`]) as a condition on the event `e`: the
/// duplicates are read once per query (an `IN` list SQLite builds once), not per event.
pub fn dedupe_on_events(c: &str) -> &'static str {
    if c == DEDUPE_EVENTS {
        "e.artifact_id NOT IN (SELECT artifact_id FROM dup_groups WHERE ord > 0 AND by_hash = 0)"
    } else {
        "e.artifact_id NOT IN (SELECT artifact_id FROM duplicates)"
    }
}

/// `sql` uses the table alias `alias` (`a.…`).
pub fn refs(sql: &str, alias: &str) -> bool {
    let pat = format!("{alias}.");
    sql.match_indices(&pat).any(|(i, _)| {
        sql[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'))
    })
}

pub fn events_derived(
    p: &Params,
    cat: &CaseCatalog,
    d: &crate::derived::Derived,
    with_range: bool,
    with_field: bool,
) -> EventsSql {
    let mut ev = Sql::default();
    // Scope and label (`f.field`) select time fields; `LIKE '%…%'` case-insensitive
    // (ASCII only, like SQLite) corresponds to "contains" here.
    let scope = scope_ids(p, cat);
    let label = if with_field { get(p, "f.field") } else { None }.map(|v| v.to_ascii_lowercase());
    if scope.is_some() || label.is_some() {
        let fields: Vec<&crate::derived::EventField> = d
            .fields_in(scope.as_deref())
            .filter(|f| {
                label
                    .as_ref()
                    .is_none_or(|l| f.label.to_ascii_lowercase().contains(l.as_str()))
            })
            .collect();
        // Large share: follow the time order of the primary key and filter (`+e.f` keeps
        // SQLite from the index `events_field`, which would then have to sort everything). Small share:
        // via the index, sort few rows.
        let n: i64 = fields.iter().map(|f| f.n).sum();
        let all: i64 = d.fields.iter().map(|f| f.n).sum();
        let col = if n * 20 >= all { "+e.f" } else { "e.f" };
        let ids: Vec<Value> = fields.iter().map(|f| Value::Integer(f.id)).collect();
        if ids.is_empty() {
            ev.push("0", vec![]);
        } else {
            ev.push(format!("{col} IN ({})", placeholders(ids.len())), ids);
        }
    }
    if with_range {
        if let Some(from) = ms(p, "from") {
            ev.push("e.t >= ?", vec![Value::Integer(from)]);
        }
        if let Some(to) = ms(p, "to") {
            ev.push("e.t < ?", vec![Value::Integer(to)]);
        }
        if let Some((a, b)) = get(p, "f.ts").and_then(parse_range) {
            ev.push(
                "(e.t >= ? AND e.t < ?)",
                vec![Value::Integer(a), Value::Integer(b)],
            );
        }
    }
    let artifacts = artifact_where(
        p,
        cat,
        Opts {
            scope: false,
            range: false,
            columns: true,
            events: true,
        },
    );
    EventsSql {
        events: ev,
        artifacts,
    }
}

/// Label of the time field of an event from `events` (column "Time field").
pub const EVENT_LABEL: &str = "(SELECT ef.label FROM event_fields ef WHERE ef.id = e.f)";

/// ORDER BY for events from `events`; same order as [`order_by`] with `events`.
/// `e.f` orders within an artifact like the field name (IDs by description and field).
pub fn events_order(p: &Params, cat: &CaseCatalog) -> (String, Vec<Value>) {
    let tie = "e.artifact_id DESC, e.f";
    if let Some((key, desc)) = sort_key(p) {
        let dir = if desc { "DESC" } else { "ASC" };
        if key == "ts" {
            return (format!("e.t {dir}, {tie}"), vec![]);
        }
        let col = if key == "field" {
            Some((EVENT_LABEL.to_string(), vec![]))
        } else if key == "description" {
            Some((title_rank(cat), vec![]))
        } else {
            column(key)
        };
        if let Some((expr, vals)) = col {
            let mut values = vals.clone();
            values.extend(vals.iter().cloned());
            values.extend(vals);
            return (
                format!("({expr} IS NULL OR {expr} = ''), {expr} COLLATE NOCASE {dir}, {tie}"),
                values,
            );
        }
    }
    (format!("e.t DESC, {tie}"), vec![])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Every filter whose clause reads the sidecar is recognised from the parameters alone.
    #[test]
    fn sidecar_filters_are_known_from_the_parameters() {
        let cat = CaseCatalog::load_lenient(&rusqlite::Connection::open_in_memory().expect("db"));
        cat.enriched
            .store(true, std::sync::atomic::Ordering::Relaxed);
        for q in [
            "tagMode=any",
            "tagMode=none",
            "tagMode=with&tags=1,2",
            "tagMode=without&tags=1",
            "commentMode=any",
            "commentMode=none",
            "bookmarked=only",
            "lists=1",
            "lists=1&listMode=without",
            "alerts=only",
            "known=exclude",
            "known=only",
            "enriched=transcript",
            "enriched=translation",
            "q=word",
        ] {
            let p: Params = q
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let sql = artifact_where(&p, &cat, ALL).sql();
            assert!(sql.contains("notes."), "{q}: {sql}");
            assert!(may_read_sidecar(&p, &cat), "{q}");
        }
        let p = Params::from([("category".to_string(), "media".to_string())]);
        assert!(!may_read_sidecar(&p, &cat));
    }

    #[test]
    fn malformed_time_ranges_are_named() {
        let cat = CaseCatalog::load_lenient(&rusqlite::Connection::open_in_memory().expect("db"));
        let p = |k: &str, v: &str| Params::from([(k.to_string(), v.to_string())]);
        assert!(invalid_time_filter(&p("from", "2026-01-01"), &cat).is_some());
        assert!(invalid_time_filter(&p("to", "x"), &cat).is_some());
        assert!(invalid_time_filter(&p("f.ts", "yesterday"), &cat).is_some());
        assert_eq!(invalid_time_filter(&p("from", "1700000000000"), &cat), None);
        assert_eq!(invalid_time_filter(&p("to", ""), &cat), None);
    }

    #[test]
    fn content_index_query_lists_trigrams() {
        assert_eq!(content_index_query("ab"), None);
        assert_eq!(
            content_index_query("Abab").as_deref(),
            Some("\"Aba\" AND \"bab\"")
        );
        assert_eq!(
            content_index_query("a\"b%").as_deref(),
            Some("\"a\"\"b\" AND \"\"\"b%\"")
        );
        assert_eq!(
            content_index_query("über").as_deref(),
            Some("\"übe\" AND \"ber\"")
        );
    }

    #[test]
    fn fts_quotes_and_prefixes() {
        assert_eq!(
            fts_query("  hello  world ").as_deref(),
            Some("\"hello\"* \"world\"*")
        );
        assert_eq!(fts_query("a\"b").as_deref(), Some("\"a\"\"b\"*"));
        assert_eq!(fts_query(" -- "), None);
        assert_eq!(fts_query("a\0b").as_deref(), Some("\"a\"* \"b\"*"));
    }

    #[test]
    fn kind_expression_covers_every_subcategory() {
        // Every subcategory except "notes" is a branch of the expression, and vice versa.
        for k in MEDIA_KINDS.iter().chain(DOCUMENT_KINDS.iter()) {
            assert!(KIND_EXPR.contains(&format!("'{k}'")), "{k}");
        }
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE km (mime TEXT)").unwrap();
        for (mime, kind) in [
            (Some("image/heic"), "images"),
            (Some("video/mp4"), "video"),
            (Some("audio/ogg"), "audio"),
            (Some("application/pdf"), "pdf"),
            (Some("application/rtf"), "word"),
            (
                Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
                "excel",
            ),
            (Some("application/vnd.ms-powerpoint"), "powerpoint"),
            (Some("application/vnd.oasis.opendocument.text"), "writer"),
            (
                Some("application/vnd.oasis.opendocument.spreadsheet"),
                "calc",
            ),
            (
                Some("application/vnd.oasis.opendocument.presentation"),
                "impress",
            ),
            (Some("text/plain"), "text"),
            (Some("application/vnd.apple.pages"), "documents-other"),
            (Some("application/zip"), "media-other"),
            (None, "media-other"),
        ] {
            c.execute("DELETE FROM km", []).unwrap();
            c.execute("INSERT INTO km VALUES (?1)", [mime]).unwrap();
            let got: String = c
                .query_row(&format!("SELECT {KIND_EXPR} FROM km"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(got, kind, "{mime:?}");
        }
    }

    /// The content filter matches values at any depth, never field names (decision R2); text
    /// that JSON escapes is still found (no raw-text pre-filter then).
    #[test]
    fn content_filter_matches_values_not_keys() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            r#"CREATE TABLE artifacts (id INTEGER PRIMARY KEY, data TEXT);
               INSERT INTO artifacts VALUES
                 (1, '{"message_type":"text","body":"Kaffee am Hafen"}'),
                 (2, '{"url":"https://example.org/x","title":"Start"}'),
                 (3, '{"note":"a message_type field"}'),
                 (4, '{"nested":{"list":["Hafenrundfahrt", 3]},"flag":true}'),
                 (5, '{"quote":"say \"hi\" \\ there"}');"#,
        )
        .unwrap();
        let cat = CaseCatalog::load_lenient(&c);
        let ids = |value: &str| -> Vec<i64> {
            let mut w = Sql::default();
            summary_filter(&mut w, &cat, value, false);
            let sql = format!(
                "SELECT a.id FROM artifacts a WHERE {} ORDER BY a.id",
                w.sql()
            );
            let mut st = c.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(w.values.iter()), |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(ids("message_type"), vec![3], "a key is not content");
        assert_eq!(ids("url"), Vec::<i64>::new());
        assert_eq!(ids("example.org"), vec![2]);
        assert_eq!(ids("hafen"), vec![1, 4], "nested values, case-insensitive");
        assert_eq!(ids("true"), vec![4], "booleans as in the JSON text");
        assert_eq!(
            ids("\"hi\""),
            vec![5],
            "escaped in JSON, found in the value"
        );
        assert_eq!(ids("\\ th"), vec![5]);
        assert_eq!(ids("%"), Vec::<i64>::new(), "LIKE wildcards are literal");
        assert!(raw_text_superset("Hafen") && !raw_text_superset("a\"b"));
    }

    /// The content column is filter-only: a sort on it keeps the default order.
    #[test]
    fn content_column_is_not_sortable() {
        let p: Params = [("sort".to_string(), "summary.asc".to_string())].into();
        assert_eq!(sort_key(&p), None);
        let p: Params = [("sort".to_string(), "d.body.desc".to_string())].into();
        assert_eq!(sort_key(&p), Some(("d.body", true)));
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("@10..20"), Some((10, 20)));
        assert_eq!(parse_range("10..20"), None);
        assert_eq!(parse_range("@x..20"), None);
    }
}
