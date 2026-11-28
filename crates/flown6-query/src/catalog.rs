//! Description files from the case file (`descriptions.yaml`), parsed with `flown6-catalog`,
//! plus the fixed grouping of categories for the data tree (group › category › description).
//!
//! This information goes to the frontend as JSON (`/api/meta`) and is embedded in the HTML
//! export so the sql.js adapter needs no YAML parser.

use flown6_catalog::{Description, FieldType};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashMap;

pub struct GroupDef {
    pub key: &'static str,
    pub label: &'static str,
    pub categories: &'static [&'static str],
}

/// Groups of the data tree; the keys correspond to the UI's icons.
pub const GROUPS: &[GroupDef] = &[
    GroupDef {
        key: "communication",
        label: "Communication",
        categories: &[
            "messaging",
            "calls",
            "contacts",
            "calendar",
            "email",
            "social",
            "voicemail",
        ],
    },
    GroupDef {
        key: "media",
        label: "Media",
        categories: &["media"],
    },
    GroupDef {
        key: "web",
        label: "Web & browser",
        categories: &[
            "browser_history",
            "browser_bookmarks",
            "browser_downloads",
            "browser_cookies",
            "browser_forms",
            "searches",
        ],
    },
    GroupDef {
        key: "locations",
        label: "Locations",
        categories: &["location", "wifi_location", "cell"],
    },
    GroupDef {
        key: "activities",
        label: "Activities",
        categories: &["activity", "app_usage", "notifications", "power", "health"],
    },
    GroupDef {
        key: "documents",
        label: "Documents",
        categories: &["documents", "notes"],
    },
    GroupDef {
        key: "technical",
        label: "Technical",
        categories: &[
            "network",
            "bluetooth",
            "accounts",
            "apps",
            "device_info",
            "sim",
            "logs",
            "filesystem",
            "extension_mismatch",
            "hidden_data",
        ],
    },
    GroupDef {
        key: "other",
        label: "Other",
        categories: &["credentials", "clipboard", "dictionary", "other"],
    },
];

pub fn category_label(cat: &str) -> &str {
    match cat {
        "messaging" => "Messages",
        "calls" => "Calls",
        "contacts" => "Contacts",
        "calendar" => "Calendar",
        "email" => "Email",
        "social" => "Social media",
        "voicemail" => "Voicemail",
        "media" => "Media files",
        "browser_history" => "Web history",
        "browser_bookmarks" => "Bookmarks",
        "browser_downloads" => "Downloads",
        "browser_cookies" => "Cookies",
        "browser_forms" => "Form data",
        "searches" => "Search terms",
        "location" => "Visited places",
        "wifi_location" => "Wi-Fi locations",
        "cell" => "Cell sites",
        "activity" => "Activities",
        "app_usage" => "App usage",
        "notifications" => "Notifications",
        "power" => "Power & charging",
        "health" => "Health",
        "documents" => "Documents",
        "notes" => "Notes",
        "credentials" => "Credentials",
        "clipboard" => "Clipboard",
        "dictionary" => "User dictionary",
        "network" => "Network",
        "bluetooth" => "Bluetooth",
        "accounts" => "User accounts",
        "apps" => "Installed apps",
        "device_info" => "Device information",
        "sim" => "SIM cards",
        "logs" => "System logs",
        "filesystem" => "File artifacts",
        "extension_mismatch" => "Wrong file extension",
        "hidden_data" => "Hidden data",
        "other" => "Other",
        other => other,
    }
}

pub fn group_of(category: &str) -> &'static str {
    GROUPS
        .iter()
        .find(|g| g.categories.contains(&category))
        .map(|g| g.key)
        .unwrap_or("other")
}

pub fn group_label(key: &str) -> &str {
    GROUPS
        .iter()
        .find(|g| g.key == key)
        .map(|g| g.label)
        .unwrap_or(key)
}

pub fn groups_json() -> Value {
    Value::Array(
        GROUPS
            .iter()
            .map(|g| {
                json!({
                    "key": g.key,
                    "label": g.label,
                    "categories": g.categories.iter().map(|c| json!({ "key": c, "label": category_label(c) })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// JSON path for `json_extract` on a field in `artifacts.data` (like the generated views).
pub fn jpath(field: &str) -> String {
    format!("$.\"{}\"", field.replace('"', "\\\""))
}

pub struct DescEntry {
    pub id: String,
    pub version: i64,
    pub sha256: String,
    pub yaml: String,
    pub parsed: Option<Description>,
    pub parse_error: Option<String>,
    /// Name of the typed view in the case file (with a suffix on collisions, like the writer).
    pub view_name: Option<String>,
    /// Local description from FLOW Identify (ADR 0060), not from the official catalog.
    pub local: bool,
}

impl DescEntry {
    pub fn category(&self) -> &str {
        match self.parsed.as_ref() {
            Some(d) => d.effective_category(),
            None => "other",
        }
    }

    pub fn group(&self) -> &'static str {
        group_of(self.category())
    }

    /// Not in the data tree nor in a category or group scope (`Description::hidden`, ADR 0082).
    pub fn hidden(&self) -> bool {
        self.parsed.as_ref().is_some_and(|d| d.hidden())
    }

    pub fn title(&self) -> String {
        match &self.parsed {
            Some(d) => d
                .title
                .clone()
                .unwrap_or_else(|| d.artifact_name().to_string()),
            None => self.id.rsplit('/').next().unwrap_or(&self.id).to_string(),
        }
    }

    pub fn is_seed(&self) -> bool {
        self.parsed
            .as_ref()
            .is_some_and(|d| d.status() == flown6_catalog::Status::Seed)
    }

    pub fn status(&self) -> &'static str {
        self.parsed
            .as_ref()
            .map(|d| d.status().as_str())
            .unwrap_or("draft")
    }

    pub fn chat(&self) -> Option<&flown6_catalog::ChatView> {
        self.parsed.as_ref()?.views.as_ref()?.chat.as_ref()
    }

    pub fn map(&self) -> Option<&flown6_catalog::MapView> {
        self.parsed.as_ref()?.views.as_ref()?.map.as_ref()
    }

    pub fn gallery(&self) -> Option<&flown6_catalog::GalleryView> {
        self.parsed.as_ref()?.views.as_ref()?.gallery.as_ref()
    }

    pub fn primary_time(&self) -> Option<String> {
        self.parsed
            .as_ref()?
            .primary_time_field()
            .map(str::to_string)
    }

    pub fn timeline_fields(&self) -> Vec<String> {
        self.parsed
            .as_ref()
            .map(|d| {
                d.timeline_fields()
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn field_label(&self, field: &str) -> String {
        self.parsed
            .as_ref()
            .and_then(|d| d.fields.get(field))
            .and_then(|f| f.label.clone())
            .unwrap_or_else(|| field.to_string())
    }

    /// Fields whose values form the summary (strings without key field, declaration order).
    pub fn summary_fields(&self) -> Vec<String> {
        let Some(d) = &self.parsed else { return vec![] };
        d.fields
            .iter()
            .filter(|(_, f)| f.ty == FieldType::String && !f.key)
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Key fields of type string (for the summary, if they are meaningful).
    pub fn key_string_fields(&self) -> Vec<String> {
        let Some(d) = &self.parsed else { return vec![] };
        d.fields
            .iter()
            .filter(|(_, f)| f.ty == FieldType::String && f.key)
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn json(&self, count: i64) -> Value {
        self.json_with(count, true)
    }

    /// Like [`DescEntry::json`]; without `excerpt` when `with_excerpt` is false (`/api/meta`: the
    /// UI shows the excerpt only in a record's detail, which carries its own; with the whole
    /// catalog it was more than half of the response).
    pub fn json_with(&self, count: i64, with_excerpt: bool) -> Value {
        let d = self.parsed.as_ref();
        let fields: Vec<Value> = d
            .map(|d| {
                d.fields
                    .iter()
                    .map(|(name, f)| json!({ "name": name, "type": f.ty.as_str(), "label": f.label, "key": f.key, "nullable": f.nullable }))
                    .collect()
            })
            .unwrap_or_default();
        let views = d
            .and_then(|d| d.views.as_ref())
            .map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            .unwrap_or(Value::Null);
        let verified: Vec<Value> = d
            .map(|d| d.verified_by.iter().map(|v| json!({ "by": v.by, "package": v.package, "date": v.date, "appVersion": v.app_version })).collect())
            .unwrap_or_default();
        let mut v = json!({
            "id": self.id,
            "version": self.version,
            "sha256": self.sha256,
            "title": self.title(),
            "description": d.and_then(|d| d.description.clone()),
            "status": self.status(),
            "seed": self.is_seed(),
            "local": self.local,
            "verifiedBy": verified,
            "platform": d.map(|d| d.platform.as_str()),
            "app": d.map(|d| json!({ "package": d.app.package, "name": d.app.name, "versions": d.app.versions })),
            "category": self.category(),
            "categoryLabel": category_label(self.category()),
            "group": self.group(),
            "hidden": self.hidden(),
            "sourceKind": d.map(|d| d.source.kind.as_str()),
            "pathGlob": d.map(|d| d.source.path_glob.clone()),
            "fields": fields,
            "views": views,
            "timelineFields": self.timeline_fields(),
            "primaryTime": self.primary_time(),
            "viewName": self.view_name,
            "derivedFrom": d.map(|d| d.derived_from.iter().map(|x| json!({ "project": x.project, "url": x.url, "license": x.license, "what": x.what })).collect::<Vec<_>>()),
            "seededAt": d.and_then(|d| d.seeded_at.clone()),
            "count": count,
            "parseError": self.parse_error,
        });
        if with_excerpt && let Some(o) = v.as_object_mut() {
            o.insert("excerpt".into(), Value::String(excerpt(&self.yaml)));
        }
        v
    }
}

/// Excerpt of the description file for the source panel: the top-level blocks that explain
/// where an artifact comes from (id, version, status, app, source, fields, views).
pub fn excerpt(yaml: &str) -> String {
    const KEEP: &[&str] = &[
        "schema", "id", "version", "title", "status", "app", "platform", "category", "source",
        "fields", "views",
    ];
    let mut out = String::new();
    let mut keep = false;
    for line in yaml.lines() {
        let top = !line.is_empty() && !line.starts_with([' ', '\t', '#', '-']);
        if top {
            let key = line.split(':').next().unwrap_or("").trim();
            keep = KEEP.contains(&key);
        }
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub struct CaseCatalog {
    pub descs: Vec<DescEntry>,
    by_id: HashMap<String, usize>,
    /// The case file has derived structures (schema ≥ 5, ADR 0013).
    pub derived: bool,
    /// Location of the carved artifacts (ADR 0028), computed on first filtering
    /// ([`crate::carved::CarvedIndex`]); inner `None`: cannot be determined, the filter checks
    /// `source_ref`.
    pub carved: std::sync::OnceLock<Option<crate::carved::CarvedIndex>>,
    /// Case index (ADR 0033): gapless ID ranges per exhibit (prefix) for records and
    /// conversations; the "Sources" filter thus becomes a range instead of path comparisons.
    pub source_ranges: HashMap<String, SourceRange>,
    /// Precomputed duplicates (schema ≥ 8): descriptions with at least one duplicate. `None`:
    /// older case files, `dedupe=1` computes live ([`crate::query::DEDUPE_LIVE`]).
    pub dup_descs: Option<std::collections::HashSet<String>>,
    /// Video filmstrips present (schema ≥ 9, `video_frames`).
    pub filmstrip: bool,
    /// Descriptions with at least one artifact (from the counters, schema ≥ 5); `None`: not
    /// known. Sorting by type thus lists only these instead of all in the catalog.
    pub used: Option<std::collections::HashSet<String>>,
    /// Counters per description (schema ≥ 5): (records, with error, deleted; deleted `None` before
    /// schema 6). "Only with errors" and "Deleted only" thus read only the affected
    /// descriptions instead of all records.
    pub desc_counts: Option<HashMap<String, DescCounts>>,
    /// Precomputed "Each file once" without further filters (table `file_once`).
    pub file_once_table: bool,
    /// Duplicate groups (schema ≥ 10, table `dup_groups`, ADR 0072): representative, rank and
    /// group size per record with duplicates; files grouped by content hash.
    pub dup_groups: bool,
    /// Complete content index (ADR 0067, optional): the content filter reads only the candidates
    /// from the trigram index.
    pub content_index: Option<crate::content_hits::ContentHits>,
    /// Kept selections of the folder filter (ADR 0069).
    pub folders: crate::folders::FolderSets,
    /// ID sets of list filters with many hits (G10).
    pub lists: crate::list_sets::ListSets,
    /// Tokens of the field names (the keys of the records' JSON), for the values check of the
    /// search (G4); `None` inside when a description could not be read (then always checked).
    pub key_tokens: std::sync::OnceLock<Option<std::collections::HashSet<String>>>,
    /// The sidecar has transcripts or translations (ADR 0071): the search also covers them.
    /// Set on opening and after an enrichment run in the viewer.
    pub enriched: std::sync::atomic::AtomicBool,
}

#[derive(Debug, Clone, Copy)]
pub struct SourceRange {
    pub artifacts: Option<(i64, i64)>,
    pub threads: Option<(i64, i64)>,
}

fn source_ranges(conn: &Connection) -> HashMap<String, SourceRange> {
    let pair = |v: &serde_json::Value| -> Option<(i64, i64)> {
        Some((v.get(0)?.as_i64()?, v.get(1)?.as_i64()?))
    };
    flown6_case::meta(conn, "sources")
        .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
        .unwrap_or_default()
        .iter()
        .filter(|s| s.get("artifactIds").is_some())
        .filter_map(|s| {
            Some((
                s["prefix"].as_str()?.to_string(),
                SourceRange {
                    artifacts: pair(&s["artifactIds"]),
                    threads: pair(&s["threadIds"]),
                },
            ))
        })
        .collect()
}

/// Local descriptions (ADR 0060) as `(id, sha256)`: `meta.local_descriptions` of the case file,
/// in the case index those of all exhibits (`meta.sources[].localDescriptions`).
fn local_descriptions(conn: &Connection) -> std::collections::HashSet<(String, String)> {
    let mut lists: Vec<serde_json::Value> = flown6_case::meta(conn, "local_descriptions")
        .and_then(|s| serde_json::from_str(&s).ok())
        .into_iter()
        .collect();
    if let Some(sources) = flown6_case::meta(conn, "sources")
        .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
    {
        lists.extend(sources.into_iter().map(|s| s["localDescriptions"].clone()));
    }
    lists
        .iter()
        .filter_map(|l| l.as_array())
        .flatten()
        .filter_map(|d| {
            Some((
                d["id"].as_str()?.to_string(),
                d["sha256"].as_str()?.to_string(),
            ))
        })
        .collect()
}

/// Descriptions with artifacts according to `description_stats`; `None` before schema 5 or unreadable.
fn used_descs(conn: &Connection) -> Option<std::collections::HashSet<String>> {
    if flown6_case::schema_version(conn).unwrap_or(0) < flown6_case::DERIVED_SCHEMA {
        return None;
    }
    let mut st = conn
        .prepare("SELECT description_id FROM description_stats WHERE n > 0")
        .ok()?;
    let rows = st.query_map([], |r| r.get::<_, String>(0)).ok()?;
    rows.collect::<Result<_, _>>().ok()
}

/// Counters of a description: (records, with error, deleted; deleted `None` before schema 6).
pub type DescCounts = (i64, i64, Option<i64>);

fn desc_counts(conn: &Connection) -> Option<HashMap<String, DescCounts>> {
    let v = flown6_case::schema_version(conn).unwrap_or(0);
    if v < flown6_case::DERIVED_SCHEMA {
        return None;
    }
    let deleted = if v >= flown6_case::DELETED_SCHEMA {
        "deleted"
    } else {
        "NULL"
    };
    let mut st = conn
        .prepare(&format!(
            "SELECT description_id, n, errors, {deleted} FROM description_stats WHERE n > 0"
        ))
        .ok()?;
    let rows = st
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
        })
        .ok()?;
    rows.collect::<Result<_, _>>().ok()
}

/// Descriptions with precomputed duplicates; `None` before schema 8.
fn dup_descs(conn: &Connection) -> Option<std::collections::HashSet<String>> {
    if flown6_case::schema_version(conn).unwrap_or(0) < flown6_case::DUPLICATES_SCHEMA {
        return None;
    }
    let mut st = conn
        .prepare("SELECT description_id FROM description_stats WHERE duplicates > 0")
        .ok()?;
    let rows = st.query_map([], |r| r.get::<_, String>(0)).ok()?;
    rows.collect::<Result<_, _>>().ok()
}

impl CaseCatalog {
    pub fn load(conn: &Connection) -> rusqlite::Result<CaseCatalog> {
        let mut st =
            conn.prepare("SELECT id, version, sha256, yaml FROM descriptions ORDER BY id")?;
        Ok(Self::build(conn, Some(&mut st)))
    }

    /// Without a readable `descriptions` table (damaged case file): empty catalog; artifacts
    /// then appear without a description.
    pub fn load_lenient(conn: &Connection) -> CaseCatalog {
        Self::build(conn, None)
    }

    fn build(conn: &Connection, st: Option<&mut rusqlite::Statement<'_>>) -> CaseCatalog {
        // Rows that cannot be read (text encoding, type) are skipped; if reading
        // aborts (damaged page), whatever was read up to then counts.
        let mut raw = vec![];
        if let Some(st) = st
            && let Ok(mut rows) = st.query([])
        {
            while let Ok(Some(r)) = rows.next() {
                let text = |i: usize| -> Option<String> {
                    match r.get_ref(i).ok()? {
                        rusqlite::types::ValueRef::Text(t) => {
                            Some(String::from_utf8_lossy(t).into_owned())
                        }
                        _ => None,
                    }
                };
                let (Some(id), Some(sha256), Some(yaml)) = (text(0), text(2), text(3)) else {
                    continue;
                };
                let version = r.get::<_, i64>(1).unwrap_or(0);
                raw.push((id, version, sha256, yaml));
            }
        }
        let mut descs = vec![];
        for (id, version, sha256, yaml) in raw {
            // Schema check as in the catalog; if it fails, still show what can be read.
            let (parsed, parse_error) = match flown6_catalog::parse_yaml(&yaml) {
                Ok(d) => (Some(d), None),
                Err(issues) => {
                    let msg = issues
                        .iter()
                        .map(|i| format!("{} {}: {}", i.check, i.at, i.message))
                        .collect::<Vec<_>>()
                        .join("; ");
                    (serde_yaml::from_str::<Description>(&yaml).ok(), Some(msg))
                }
            };
            descs.push(DescEntry {
                id,
                version,
                sha256,
                yaml,
                parsed,
                parse_error,
                view_name: None,
                local: false,
            });
        }
        let names: HashMap<String, String> = {
            let parsed: Vec<&Description> =
                descs.iter().filter_map(|d| d.parsed.as_ref()).collect();
            flown6_case::writer::view_names(&parsed)
                .into_iter()
                .map(|(d, n)| (d.id.clone(), n))
                .collect()
        };
        let local = local_descriptions(conn);
        for d in &mut descs {
            d.view_name = names.get(&d.id).cloned();
            d.local = local.contains(&(d.id.clone(), d.sha256.clone()));
        }
        let by_id = descs
            .iter()
            .enumerate()
            .map(|(i, d)| (d.id.clone(), i))
            .collect();
        let derived = flown6_case::schema_version(conn).unwrap_or(0) >= flown6_case::DERIVED_SCHEMA;
        CaseCatalog {
            descs,
            by_id,
            derived,
            carved: std::sync::OnceLock::new(),
            source_ranges: source_ranges(conn),
            dup_descs: dup_descs(conn),
            filmstrip: flown6_case::schema_version(conn).unwrap_or(0)
                >= flown6_case::FILMSTRIP_SCHEMA,
            used: used_descs(conn),
            desc_counts: desc_counts(conn),
            file_once_table: conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'file_once'",
                    [],
                    |_| Ok(()),
                )
                .is_ok(),
            dup_groups: conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'dup_groups'",
                    [],
                    |_| Ok(()),
                )
                .is_ok(),
            content_index: crate::content_hits::for_case(conn),
            folders: Default::default(),
            lists: Default::default(),
            key_tokens: Default::default(),
            enriched: std::sync::atomic::AtomicBool::new(flown6_case::enrich::any(conn, "notes")),
        }
    }

    pub fn get(&self, id: &str) -> Option<&DescEntry> {
        self.by_id.get(id).map(|&i| &self.descs[i])
    }

    pub fn ids_where(&self, f: impl Fn(&DescEntry) -> bool) -> Vec<String> {
        self.descs
            .iter()
            .filter(|d| f(d))
            .map(|d| d.id.clone())
            .collect()
    }

    pub fn descriptions_json(&self, counts: &HashMap<String, i64>) -> Value {
        self.descriptions_json_with(counts, true)
    }

    /// Like [`CaseCatalog::descriptions_json`], optionally without the excerpts
    /// ([`DescEntry::json_with`]).
    pub fn descriptions_json_with(
        &self,
        counts: &HashMap<String, i64>,
        with_excerpt: bool,
    ) -> Value {
        Value::Array(
            self.descs
                .iter()
                .map(|d| d.json_with(counts.get(&d.id).copied().unwrap_or(0), with_excerpt))
                .collect(),
        )
    }
}

/// Meaningful key value: not empty, no opaque ID (digits, hex/UUID) and no file path
/// (without `://`, with `/` or `\`). Identical in `web/src/summary.ts`.
pub fn speaking_key(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let opaque = t
        .chars()
        .all(|c| c.is_ascii_hexdigit() || matches!(c, '-' | '_' | ':' | '{' | '}'));
    let path = !t.contains("://") && (t.contains('/') || t.contains('\\'));
    !opaque && !path
}

/// Summary of an artifact: one meaningful key, then the first non-empty string fields
/// (three in total), otherwise the first scalar values; identical in the sql.js adapter
/// (`web/src/summary.ts`).
pub fn summary(desc: Option<&DescEntry>, data: &Value) -> String {
    let Some(obj) = data.as_object() else {
        return String::new();
    };
    let mut parts: Vec<String> = vec![];
    // One meaningful key (package name, SSID, setting name, URL …) comes first; opaque IDs
    // and file paths (they are in "Path in image") do not.
    for k in desc.map(|d| d.key_string_fields()).unwrap_or_default() {
        if let Some(Value::String(s)) = obj.get(&k)
            && speaking_key(s)
        {
            parts.push(s.trim().to_string());
            break;
        }
    }
    let fields = desc.map(|d| d.summary_fields()).unwrap_or_default();
    for f in &fields {
        if let Some(Value::String(s)) = obj.get(f)
            && !s.trim().is_empty()
        {
            parts.push(s.trim().to_string());
        }
        if parts.len() == 3 {
            break;
        }
    }
    if parts.is_empty() {
        for v in obj.values() {
            match v {
                Value::String(s) if !s.trim().is_empty() => parts.push(s.trim().to_string()),
                Value::Number(n) => parts.push(n.to_string()),
                Value::Bool(b) => parts.push(b.to_string()),
                _ => {}
            }
            if parts.len() == 3 {
                break;
            }
        }
    }
    let joined = parts.join(" · ");
    if joined.chars().count() > 300 {
        joined.chars().take(300).collect::<String>() + "…"
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_cover_all_categories() {
        for c in [
            "messaging",
            "calls",
            "contacts",
            "calendar",
            "email",
            "social",
            "voicemail",
            "media",
            "browser_history",
            "browser_bookmarks",
            "browser_downloads",
            "browser_cookies",
            "browser_forms",
            "searches",
            "location",
            "wifi_location",
            "cell",
            "activity",
            "app_usage",
            "notifications",
            "power",
            "health",
            "documents",
            "notes",
            "credentials",
            "clipboard",
            "dictionary",
            "network",
            "bluetooth",
            "accounts",
            "apps",
            "device_info",
            "sim",
            "logs",
            "filesystem",
            "other",
        ] {
            assert!(GROUPS.iter().any(|g| g.categories.contains(&c)), "{c}");
            assert_ne!(category_label(c), c, "{c} needs a label");
        }
        assert_eq!(group_of("browser_cookies"), "web");
        // Older case files: file system media and documents into their groups.
        for (tail, cat) in [
            ("media", "media"),
            ("documents", "documents"),
            ("timestamps", "filesystem"),
        ] {
            let yaml = format!(
                "schema: 1\nid: ios/filesystem/{tail}\nversion: 1\napp: {{ package: filesystem, versions: [] }}\nplatform: ios\ncategory: filesystem\nsource: {{ kind: file, path_glob: \"**/*\" }}\nfields: {{ path: {{ from: path, type: string }} }}\nfixtures: []\nground_truth: []\n"
            );
            let e = DescEntry {
                id: format!("ios/filesystem/{tail}"),
                version: 1,
                sha256: String::new(),
                parsed: Some(flown6_catalog::parse_yaml(&yaml).expect("yaml")),
                yaml,
                parse_error: None,
                view_name: None,
                local: false,
            };
            assert_eq!(e.category(), cat, "{tail}");
            // Only the timestamps (one row per file) stay out of the tree (ADR 0082).
            assert_eq!(e.hidden(), tail == "timestamps", "{tail}");
            assert_eq!(e.json(0)["hidden"], tail == "timestamps", "{tail}");
        }
        assert_eq!(group_of("unknown"), "other");
    }

    #[test]
    fn summary_takes_one_key_and_three_parts() {
        let yaml = "schema: 1\nid: ios/x/c\nversion: 1\napp: { package: x, versions: [] }\nplatform: ios\ncategory: other\nsource: { kind: file, path_glob: \"**/*\" }\nfields:\n  k1: { from: k1, type: string, key: true }\n  k2: { from: k2, type: string, key: true }\n  k3: { from: k3, type: string, key: true }\n  a: { from: a, type: string }\n  b: { from: b, type: string }\n  c: { from: c, type: string }\nfixtures: []\nground_truth: []\n";
        let e = DescEntry {
            id: "ios/x/c".into(),
            version: 1,
            sha256: String::new(),
            parsed: Some(flown6_catalog::parse_yaml(yaml).expect("yaml")),
            yaml: yaml.into(),
            parse_error: None,
            view_name: None,
            local: false,
        };
        let data = serde_json::json!({
            "k1": "1234", "k2": "Home WiFi", "k3": "Office", "a": "x", "b": "y", "c": "z"
        });
        // Opaque k1 skipped, only the first meaningful key (k2), then two fields: three parts.
        assert_eq!(summary(Some(&e), &data), "Home WiFi · x · y");
        let data = serde_json::json!({ "k1": "Name", "k2": "Other", "k3": "Third", "a": "x" });
        assert_eq!(summary(Some(&e), &data), "Name · x");
    }

    #[test]
    fn excerpt_keeps_source_and_fields() {
        let y = "schema: 1\nid: a/b/c\nfixtures:\n  - x\nsource:\n  kind: sqlite\nfields:\n  a: { from: a, type: string }\nground_truth: [y]\n";
        let e = excerpt(y);
        assert!(e.contains("source:\n  kind: sqlite"));
        assert!(e.contains("fields:"));
        assert!(!e.contains("fixtures"));
        assert!(!e.contains("ground_truth"));
    }
}
