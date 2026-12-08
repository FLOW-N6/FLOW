//! Catalog level (ADR 0078): which capabilities of the engine a description file needs.
//!
//! The engine supports [`CATALOG_LEVEL`]. A description declares the level it needs with the
//! top-level field `requires` (without it: 1). The level is computed from [`FEATURES`], never
//! estimated: `flowN6 validate` checks the declared value, `flowN6 validate --fix-requires`
//! writes it. Loading skips files that need a higher level instead of failing the catalog.

use crate::load::Issue;
use crate::model::Description;

/// Catalog level of this engine. Level 1 = everything the schema offered on 2026-11-21.
///
/// Raise it when the description schema gains a capability that a description can use, and add
/// one entry per capability to [`FEATURES`]. Bug fixes and performance work do not change it.
pub const CATALOG_LEVEL: u32 = 6;

/// SHA-256 of `catalog/schema/description.v1.json` (LF line endings) at [`CATALOG_LEVEL`].
/// The test `schema_change_needs_a_level_decision` compares it, so that no capability is added to
/// the schema without deciding about the level.
pub const SCHEMA_SHA256: &str = "77d953653bb2540fa99d634d0eb6a3fafc1ca07791de27bdfc2f046767325d9f";

/// A capability added after level 1.
pub struct Feature {
    /// Short name for messages, e.g. `decode: zstd`.
    pub name: &'static str,
    /// First catalog level that has it (≥ 2).
    pub since: u32,
    /// Does the description use it?
    pub used: fn(&Description) -> bool,
}

/// All capabilities added after level 1, ordered by `since`.
///
/// Example entry for a new decode step at level 2:
/// `Feature { name: "decode: zstd", since: 2, used: |d| d.source.decode.values().any(|s| s.steps().contains(&Decode::Zstd)) }`
pub const FEATURES: &[Feature] = &[
    // ADR 0085: data exports of apps and providers.
    Feature {
        name: "kind: export",
        since: 2,
        used: |d| d.source.kind == crate::model::SourceKind::Export,
    },
    // ADR 0085: Outlook PST/OST/MSG in `kind: email` (item kinds, attachment lists); an older
    // engine would read them as RFC 5322 and report every store as a file error.
    Feature {
        name: "email: Outlook PST/OST/MSG",
        since: 2,
        used: |d| {
            let g = d.source.path_glob.to_ascii_lowercase();
            d.source.kind == crate::model::SourceKind::Email
                && (g.contains("pst") || g.contains("ost") || g.contains("msg"))
        },
    },
    // ADR 0089: tables (CSV/TSV/XLSX) and time patterns, for own importers and the catalog.
    Feature {
        name: "kind: table",
        since: 3,
        used: |d| d.source.kind == crate::model::SourceKind::Table,
    },
    Feature {
        name: "format: pattern",
        since: 3,
        used: |d| {
            d.fields
                .values()
                .any(|f| f.format == Some(crate::model::DatetimeFormat::Pattern))
        },
    },
    // Text lines the pattern does not match become an extraction note; `unmatched: expected`
    // marks patterns that pick lines on purpose.
    Feature {
        name: "unmatched: expected",
        since: 4,
        used: |d| !d.source.unmatched.is_report(),
    },
    // ADR 0088 addendum (schema 12): zone-less local times marked per record; an older engine
    // would read `local` as the name of a zone field and fail every row.
    Feature {
        name: "tz: local",
        since: 5,
        used: |d| {
            d.fields
                .values()
                .any(|f| f.tz.as_deref() == Some(crate::model::TZ_LOCAL))
        },
    },
    // The untouched source column as raw value, and the documented magnitude exception; an
    // older engine rejects the unknown attributes.
    Feature {
        name: "raw: <column>",
        since: 5,
        used: |d| d.fields.values().any(|f| f.raw.is_some()),
    },
    Feature {
        name: "magnitude: <reason>",
        since: 5,
        used: |d| d.fields.values().any(|f| f.magnitude.is_some()),
    },
    // geo-rel G2: whose positions the map points are (`views.map.subject`); an older engine
    // rejects the unknown field, and would treat every point as a track of the device.
    Feature {
        name: "views.map.subject",
        since: 5,
        used: |d| {
            d.views
                .as_ref()
                .and_then(|v| v.map.as_ref())
                .is_some_and(|m| m.subject.is_some())
        },
    },
    // ADR 0092: OneNote sections and tables of contents.
    Feature {
        name: "kind: onenote",
        since: 6,
        used: |d| d.source.kind == crate::model::SourceKind::Onenote,
    },
];

/// Level a description needs according to [`FEATURES`] (at least 1).
pub fn required_level(d: &Description) -> u32 {
    required_level_with(d, FEATURES)
}

/// [`required_level`] against an explicit feature table (tests).
pub fn required_level_with(d: &Description, features: &[Feature]) -> u32 {
    features
        .iter()
        .filter(|f| (f.used)(d))
        .map(|f| f.since)
        .max()
        .unwrap_or(1)
        .max(1)
}

/// Declared level of a description (`requires`, default 1).
pub fn declared_level(d: &Description) -> u32 {
    d.requires.unwrap_or(1)
}

/// Static check of `requires` against the computed level and the engine level.
pub fn check(d: &Description) -> Vec<Issue> {
    check_with(d, FEATURES, CATALOG_LEVEL)
}

/// [`check`] against an explicit feature table and engine level (tests).
pub fn check_with(d: &Description, features: &[Feature], engine_level: u32) -> Vec<Issue> {
    let mut out = Vec::new();
    let needed = required_level_with(d, features);
    let used: Vec<&str> = features
        .iter()
        .filter(|f| f.since == needed && (f.used)(d))
        .map(|f| f.name)
        .collect();
    let fix = "run `flowN6 validate --fix-requires`";
    match d.requires {
        Some(1) => out.push(Issue::new(
            "schema",
            "requires",
            format!("`requires: 1` is the default, leave the field out ({fix})"),
        )),
        Some(n) if n > engine_level => out.push(Issue::new(
            "schema",
            "requires",
            format!(
                "needs catalog level {n}, this FLOW supports level {engine_level} – update FLOW"
            ),
        )),
        _ => {}
    }
    let declared = declared_level(d);
    if declared < needed {
        out.push(Issue::new(
            "schema",
            "requires",
            format!(
                "uses {} (catalog level {needed}) but declares level {declared}; an older FLOW \
                 would fail on this file instead of skipping it – set `requires: {needed}` ({fix})",
                used.join(", ")
            ),
        ));
    } else if declared > needed && declared <= engine_level {
        out.push(Issue::new(
            "schema",
            "requires",
            format!(
                "declares level {declared} but only needs level {needed}; an older FLOW would \
                 skip it needlessly ({fix})"
            ),
        ));
    }
    out
}

/// Why a raw description (before schema check and typed parse) is too new for this engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TooNew {
    /// `requires` above [`CATALOG_LEVEL`].
    Level(u64),
    /// `schema` above [`crate::SCHEMA_VERSION`].
    Schema(u64),
}

impl TooNew {
    /// Level for display and `meta.skipped_descriptions` (`schema: 2` counts as unknown: 0).
    pub fn level(&self) -> u64 {
        match self {
            TooNew::Level(n) => *n,
            TooNew::Schema(_) => 0,
        }
    }
}

impl std::fmt::Display for TooNew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TooNew::Level(n) => write!(
                f,
                "needs catalog level {n}, this FLOW supports level {CATALOG_LEVEL} – update FLOW"
            ),
            TooNew::Schema(n) => write!(
                f,
                "description schema {n}, this FLOW reads schema {} – update FLOW",
                crate::SCHEMA_VERSION
            ),
        }
    }
}

/// Checks the raw document: `None` if this engine can read it (or it is not even an object –
/// the schema check reports that).
pub fn too_new(raw: &serde_json::Value) -> Option<TooNew> {
    if let Some(s) = raw.get("schema").and_then(serde_json::Value::as_u64)
        && s > u64::from(crate::SCHEMA_VERSION)
    {
        return Some(TooNew::Schema(s));
    }
    match raw.get("requires").and_then(serde_json::Value::as_u64) {
        Some(n) if n > u64::from(CATALOG_LEVEL) => Some(TooNew::Level(n)),
        _ => None,
    }
}

/// Sets `requires: <level>` in the YAML text (`level` 1: removes the line). Only the top-level
/// line `requires:` is touched; it goes directly below `schema:`. Everything else stays byte for
/// byte, including comments and line endings.
pub fn set_requires(yaml: &str, level: u32) -> String {
    let nl = if yaml.contains("\r\n") { "\r\n" } else { "\n" };
    let is_requires = |l: &str| {
        l.strip_prefix("requires:")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
    };
    let mut out = String::with_capacity(yaml.len() + 16);
    let mut written = level <= 1;
    let mut lines = yaml.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let content = line.trim_end_matches(['\n', '\r']);
        if is_requires(content) {
            if !written {
                out.push_str(&format!("requires: {level}{nl}"));
                written = true;
            }
            continue;
        }
        out.push_str(line);
        if !written && content.starts_with("schema:") {
            // Insert right after `schema:` unless a `requires:` line follows anyway.
            let next_is_requires = lines
                .peek()
                .is_some_and(|n| is_requires(n.trim_end_matches(['\n', '\r'])));
            if !next_is_requires {
                if !line.ends_with('\n') {
                    out.push_str(nl);
                }
                out.push_str(&format!("requires: {level}{nl}"));
                written = true;
            }
        }
    }
    if !written {
        // No `schema:` line (invalid file anyway): put it at the top.
        return format!("requires: {level}{nl}{out}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Decode, DecodeSteps};

    const YAML: &str = "schema: 1\nid: android/com.x.y/msgs\nversion: 1\napp: { package: com.x.y, versions: [\"1\"] }\nplatform: android\ncategory: other\nsource:\n  kind: sqlite\n  path_glob: \"a.db\"\n  query: SELECT id FROM t\n  decode: { payload: protobuf }\nfields:\n  n: { from: id, type: string }\nfixtures: [fixtures/com.x.y/1/a]\nground_truth: [truth/com.x.y/1/truth.jsonl]\n";

    fn desc(yaml: &str) -> Description {
        crate::parse_yaml(yaml).expect("parse")
    }

    fn uses_protobuf(d: &Description) -> bool {
        d.source
            .decode
            .values()
            .any(|s: &DecodeSteps| s.steps().contains(&Decode::Protobuf))
    }

    fn uses_query(d: &Description) -> bool {
        d.source.query.is_some()
    }

    /// A pretend future: protobuf came with level 3, queries with level 2.
    const FUTURE: &[Feature] = &[
        Feature {
            name: "query",
            since: 2,
            used: uses_query,
        },
        Feature {
            name: "decode: protobuf",
            since: 3,
            used: uses_protobuf,
        },
    ];

    #[test]
    fn level_1_needs_nothing() {
        let d = desc(YAML);
        assert_eq!(required_level(&d), 1);
        assert!(check(&d).is_empty());
    }

    #[test]
    fn highest_used_feature_wins() {
        let d = desc(YAML);
        assert_eq!(required_level_with(&d, FUTURE), 3);
        let no_decode = desc(&YAML.replace("  decode: { payload: protobuf }\n", ""));
        assert_eq!(required_level_with(&no_decode, FUTURE), 2);
    }

    #[test]
    fn check_reports_missing_too_low_too_high_and_redundant() {
        let d = desc(YAML);
        let missing = check_with(&d, FUTURE, 3);
        assert_eq!(missing.len(), 1, "{missing:?}");
        assert!(missing[0].message.contains("decode: protobuf"));
        assert!(missing[0].message.contains("requires: 3"));

        let with = |yaml: &str, n: u32| {
            let mut d = desc(yaml);
            d.requires = Some(n);
            d
        };
        assert_eq!(check_with(&with(YAML, 2), FUTURE, 3).len(), 1);
        assert!(check_with(&with(YAML, 3), FUTURE, 3).is_empty());

        let i = check_with(
            &with(&YAML.replace("  decode: { payload: protobuf }\n", ""), 3),
            FUTURE,
            3,
        );
        assert_eq!(i.len(), 1);
        assert!(i[0].message.contains("only needs level 2"), "{i:?}");

        let redundant = desc(&YAML.replace("schema: 1\n", "schema: 1\nrequires: 1\n"));
        assert!(check(&redundant)[0].message.contains("default"));

        let i = check_with(&with(YAML, 9), FUTURE, 3);
        assert!(i.iter().any(|x| x.message.contains("update FLOW")), "{i:?}");
    }

    #[test]
    fn too_new_reads_raw_documents() {
        let v = |s: &str| serde_yaml::from_str::<serde_json::Value>(s).expect("yaml");
        assert_eq!(too_new(&v(YAML)), None);
        let lvl = CATALOG_LEVEL + 1;
        assert_eq!(
            too_new(&v(&format!("schema: 1\nrequires: {lvl}\nwhatever: x\n"))),
            Some(TooNew::Level(u64::from(lvl)))
        );
        assert_eq!(too_new(&v("schema: 2\nid: x\n")), Some(TooNew::Schema(2)));
        assert_eq!(too_new(&v("schema: 1\nrequires: 1\n")), None);
        assert_eq!(too_new(&v("- a\n- b\n")), None);
    }

    #[test]
    fn set_requires_edits_only_that_line() {
        let with = set_requires(YAML, 3);
        assert!(with.starts_with("schema: 1\nrequires: 3\nid:"), "{with}");
        assert_eq!(set_requires(&with, 1), YAML);
        assert_eq!(set_requires(&with, 3), with);
        let changed = set_requires(&with, 2);
        assert!(changed.starts_with("schema: 1\nrequires: 2\nid:"));
        assert_eq!(set_requires(YAML, 1), YAML);

        // CRLF and comments stay; nested `requires:` (variants) is not touched.
        let crlf =
            "schema: 1   # v1\r\nid: a\r\nsource:\r\n  variants:\r\n    - requires: { t: [a] }\r\n";
        let out = set_requires(crlf, 2);
        assert_eq!(
            out,
            "schema: 1   # v1\r\nrequires: 2\r\nid: a\r\nsource:\r\n  variants:\r\n    - requires: { t: [a] }\r\n"
        );
        assert_eq!(set_requires(&out, 1), crlf);

        // `requires:` somewhere else at top level is moved below `schema:`.
        let elsewhere = YAML.replace("version: 1\n", "version: 1\nrequires: 5\n");
        let moved = set_requires(&elsewhere, 2);
        assert!(moved.starts_with("schema: 1\nrequires: 2\nid:"));
        assert_eq!(moved.matches("requires:").count(), 1);
    }

    #[test]
    // At catalog level 1 the ranges below are empty; the test bites from level 2 on.
    #[allow(clippy::impossible_comparisons, clippy::reversed_empty_ranges)]
    fn feature_table_is_consistent() {
        let mut names = std::collections::HashSet::new();
        let mut last = 2;
        for f in FEATURES {
            assert!(
                (2..=CATALOG_LEVEL).contains(&f.since),
                "{}: since {} outside 2..={CATALOG_LEVEL}",
                f.name,
                f.since
            );
            assert!(f.since >= last, "FEATURES must be ordered by `since`");
            last = f.since;
            assert!(names.insert(f.name), "duplicate feature {}", f.name);
        }
        for level in 2..=CATALOG_LEVEL {
            assert!(
                FEATURES.iter().any(|f| f.since == level),
                "catalog level {level} has no entry in FEATURES"
            );
        }
    }

    #[test]
    fn schema_change_needs_a_level_decision() {
        let text = crate::load::SCHEMA_JSON.replace("\r\n", "\n");
        let actual = crate::sha256_hex(text.as_bytes());
        assert_eq!(
            actual, SCHEMA_SHA256,
            "catalog/schema/description.v1.json changed (ADR 0078). If the change adds something a \
             description can use, raise CATALOG_LEVEL and add an entry to FEATURES; in every case \
             set SCHEMA_SHA256 to {actual}"
        );
    }
}
