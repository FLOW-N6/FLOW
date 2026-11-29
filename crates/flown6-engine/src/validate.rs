//! `flowN6 validate`: the four checks from section 6 plus the PII gate.
//!
//! 1. Schema (JSON schema + static checks from `flown6-catalog`)
//! 2. Fixture run (only this description file, fixtures as a directory image; >1 % errors or
//!    zero rows → fail)
//! 3. Ground truth match (each row matches exactly one artifact; `expect` exactly)
//! 4. Determinism (two runs → byte-identical case file)
//!
//! The CLI appends the CASE/SHACL check of the determinism run (exporter crate).

use crate::runner::{RunOptions, run};
use crate::value::Value;
use flown6_catalog::pii::{PiiHit, coordinate_leaks, scan_bytes, scan_text};
use flown6_catalog::truth::{TruthEntry, load_truth};
use flown6_catalog::{Catalog, CheckContext, FieldType, Issue, Loaded, Status, static_checks};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Fixed timestamp for validation runs (determinism).
pub const VALIDATION_CREATED_AT: &str = "2000-01-01T00:00:00Z";
/// At most 1 % conversion errors on the description's own fixture.
pub const MAX_ERROR_RATE: f64 = 0.01;

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub check: &'static str,
    pub passed: bool,
    pub issues: Vec<Issue>,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidationReport {
    pub id: Option<String>,
    pub file: String,
    pub passed: bool,
    pub checks: Vec<CheckResult>,
    /// Path of the case file from the first fixture run (temporary, for follow-up checks).
    #[serde(skip)]
    pub fixture_case: Option<PathBuf>,
    #[serde(skip)]
    _tmp: Option<std::sync::Arc<tempfile::TempDir>>,
}

impl ValidationReport {
    /// Report for a file that already fails when loading (schema).
    pub fn failed(file: &Path, issues: Vec<Issue>) -> ValidationReport {
        let mut rep = ValidationReport {
            id: None,
            file: file.display().to_string(),
            passed: true,
            checks: Vec::new(),
            fixture_case: None,
            _tmp: None,
        };
        rep.push(check("schema", issues, serde_json::Value::Null));
        rep
    }

    pub fn push(&mut self, c: CheckResult) {
        if !c.passed {
            self.passed = false;
        }
        self.checks.push(c);
    }
}

pub struct ValidateOptions<'a> {
    pub catalog_root: &'a Path,
    /// `id` must match the file path (off in the catalog, not for `staging/`).
    pub enforce_path: bool,
    pub third_party_licenses: Option<&'a str>,
}

fn check(name: &'static str, issues: Vec<Issue>, details: serde_json::Value) -> CheckResult {
    CheckResult {
        check: name,
        passed: issues.is_empty(),
        issues,
        details,
    }
}

/// An artifact from a fixture run.
#[derive(Debug, Clone)]
pub struct RunArtifact {
    pub id: i64,
    pub description_id: String,
    pub source_path: String,
    pub source_ref: String,
    pub data: serde_json::Map<String, serde_json::Value>,
    pub error: Option<String>,
}

/// Image roots of the fixtures: `fixtures/<package>/<version>/`.
pub fn fixture_roots(catalog_root: &Path, fixtures: &[String]) -> Vec<PathBuf> {
    let mut roots = BTreeSet::new();
    for f in fixtures {
        let parts: Vec<&str> = f.split('/').collect();
        if parts.len() >= 4 && parts[0] == "fixtures" {
            roots.insert(catalog_root.join(parts[0]).join(parts[1]).join(parts[2]));
        }
    }
    roots.into_iter().collect()
}

/// Runs a single description file against a directory and reads the artifacts back.
pub fn run_single(
    loaded: &Loaded,
    catalog_root: &Path,
    image_dir: &Path,
    out: &Path,
) -> Result<(crate::RunReport, Vec<RunArtifact>), String> {
    let image = flown6_image::open_image(image_dir).map_err(|e| e.to_string())?;
    let catalog = Catalog {
        root: catalog_root.to_path_buf(),
        descriptions: vec![loaded.clone()],
        skipped: Vec::new(),
    };
    let opts = RunOptions {
        created_at: Some(VALIDATION_CREATED_AT.into()),
        image_label: "fixture".into(),
        write_report: false,
        any_platform: true,
        ..Default::default()
    };
    let report =
        run(&catalog, image.as_ref(), out, &opts, &mut |_| {}).map_err(|e| e.to_string())?;
    let artifacts = read_artifacts(out).map_err(|e| e.to_string())?;
    Ok((report, artifacts))
}

pub fn read_artifacts(case: &Path) -> Result<Vec<RunArtifact>, flown6_case::CaseError> {
    let conn = flown6_case::open_read_only(case)?;
    let mut st = conn.prepare(
        "SELECT a.id, a.description_id, f.path, a.source_ref, a.data, a.error FROM artifacts a JOIN source_files f ON f.id = a.source_file_id ORDER BY a.id",
    )?;
    let rows = st.query_map([], |r| {
        let data: String = r.get(4)?;
        Ok(RunArtifact {
            id: r.get(0)?,
            description_id: r.get(1)?,
            source_path: r.get(2)?,
            source_ref: r.get(3)?,
            data: serde_json::from_str(&data).unwrap_or_default(),
            error: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Fully validates a loaded description file.
pub fn validate(loaded: &Loaded, opts: &ValidateOptions<'_>) -> ValidationReport {
    let d = &loaded.desc;
    let mut rep = ValidationReport {
        id: Some(d.id.clone()),
        file: loaded.file.display().to_string(),
        passed: true,
        checks: Vec::new(),
        fixture_case: None,
        _tmp: None,
    };

    // 1. Schema
    let ctx = CheckContext {
        catalog_root: opts.catalog_root,
        enforce_path: opts.enforce_path,
        third_party_licenses: opts.third_party_licenses,
    };
    let issues = static_checks(loaded, &ctx);
    let schema_ok = issues.is_empty();
    rep.push(check("schema", issues, serde_json::Value::Null));
    if !schema_ok {
        return rep;
    }
    // Unit by magnitude without a documented exception (decision engine-F11): a warning, the
    // check passes.
    let warnings = flown6_catalog::magnitude::warnings(d);
    if !warnings.is_empty() {
        rep.push(CheckResult {
            check: "magnitude",
            passed: true,
            issues: warnings,
            details: serde_json::Value::Null,
        });
    }

    let tmp = match tempfile::tempdir() {
        Ok(t) => std::sync::Arc::new(t),
        Err(e) => {
            rep.push(check(
                "fixture",
                vec![Issue::new("fixture", "", format!("Temp directory: {e}"))],
                serde_json::Value::Null,
            ));
            return rep;
        }
    };

    // 2. Fixture run
    let roots = fixture_roots(opts.catalog_root, &d.fixtures);
    let mut issues = Vec::new();
    let mut artifacts = Vec::new();
    let mut rows = 0u64;
    let mut errors = 0u64;
    let mut matched_paths = BTreeSet::new();
    let mut used_variants = BTreeSet::new();
    if roots.is_empty() {
        issues.push(Issue::new(
            "fixture",
            "fixtures",
            "Fixtures must be under fixtures/<package>/<version>/<device path>",
        ));
    }
    for (i, root) in roots.iter().enumerate() {
        let out = tmp.path().join(format!("fixture-{i}.db"));
        match run_single(loaded, opts.catalog_root, root, &out) {
            Ok((report, arts)) => {
                for r in &report.results {
                    rows += r.rows;
                    errors += r.errors;
                    for f in &r.files {
                        matched_paths.insert(root.join(&f.path));
                        if let Some(e) = &f.error {
                            issues.push(Issue::new(
                                "fixture",
                                &f.path,
                                format!("File not processable: {e}"),
                            ));
                        }
                        if let Some(u) = &f.uncovered {
                            issues.push(Issue::new(
                                "fixture",
                                &f.path,
                                format!("Structure not covered: {}", u.reason),
                            ));
                        }
                        if let Some(v) = &f.variant {
                            used_variants.insert(v.clone());
                            issues.extend(variant_column_issues(d, root, &f.path, v));
                        }
                        for s in &f.error_samples {
                            issues.push(Issue::new(
                                "fixture",
                                &f.path,
                                format!("Conversion error: {s}"),
                            ));
                        }
                    }
                }
                artifacts.extend(arts);
                if i == 0 {
                    rep.fixture_case = Some(out);
                }
            }
            Err(e) => issues.push(Issue::new("fixture", root.display().to_string(), e)),
        }
    }
    for f in &d.fixtures {
        let p = opts.catalog_root.join(f);
        if !matched_paths.contains(&p)
            && !matched_paths.iter().any(|m| {
                m.parent() == p.parent() && d.source.kind == flown6_catalog::SourceKind::Leveldb
            })
        {
            issues.push(Issue::new(
                "fixture",
                f,
                "Fixture is not matched by path_glob",
            ));
        }
    }
    // A variant without a fixture would be unchecked, and its error would only show on real data.
    for v in &d.source.variants {
        if !used_variants.contains(&v.name) {
            issues.push(Issue::new(
                "fixture",
                "source.variants",
                format!("Variant `{}` is not matched by any fixture", v.name),
            ));
        }
    }
    if rows == 0 && issues.is_empty() {
        issues.push(Issue::new("fixture", "", "zero rows on its own fixture"));
    }
    let rate = if rows > 0 {
        errors as f64 / rows as f64
    } else {
        0.0
    };
    // Individual conversion errors up to 1 % are allowed; the examples above remain hints only.
    if rate <= MAX_ERROR_RATE {
        issues.retain(|i| !i.message.starts_with("Conversion error"));
    } else {
        issues.push(Issue::new(
            "fixture",
            "",
            format!("{:.1} % conversion errors (limit 1 %)", rate * 100.0),
        ));
    }
    let fixture_ok = issues.is_empty();
    rep.push(check(
        "fixture",
        issues,
        serde_json::json!({ "rows": rows, "errors": errors }),
    ));

    // 3. Ground Truth
    let mut issues = Vec::new();
    let mut entries: Vec<TruthEntry> = Vec::new();
    for t in &d.ground_truth {
        match load_truth(&opts.catalog_root.join(t)) {
            Ok(es) => entries.extend(es.into_iter().filter(|e| e.artifact == d.id)),
            Err(e) => issues.push(Issue::new("ground_truth", t, e.to_string())),
        }
    }
    if d.status() == Status::Draft {
        issues.push(Issue::new(
            "ground_truth",
            "status",
            "status: draft – not merged without confirmed ground truth",
        ));
    }
    if entries.is_empty() && issues.is_empty() {
        issues.push(Issue::new(
            "ground_truth",
            "",
            format!("no ground truth row for `{}`", d.id),
        ));
    }
    let mine: Vec<&RunArtifact> = artifacts
        .iter()
        .filter(|a| a.description_id == d.id)
        .collect();
    let (matched, gt_issues) = check_truth(d, &entries, &mine);
    issues.extend(gt_issues);
    if !fixture_ok && issues.is_empty() {
        issues.push(Issue::new(
            "ground_truth",
            "",
            "skipped: fixture run failed",
        ));
    }
    rep.push(check(
        "ground_truth",
        issues,
        serde_json::json!({ "entries": entries.len(), "matched": matched }),
    ));

    // 4. Determinism
    let mut issues = Vec::new();
    if let Some(root) = roots.first() {
        let a = tmp.path().join("det-a.db");
        let b = tmp.path().join("det-b.db");
        let ra = run_single(loaded, opts.catalog_root, root, &a);
        let rb = run_single(loaded, opts.catalog_root, root, &b);
        match (
            ra,
            rb,
            flown6_case::file_sha256(&a),
            flown6_case::file_sha256(&b),
        ) {
            (Ok(_), Ok(_), Ok(ha), Ok(hb)) => {
                if ha != hb {
                    issues.push(Issue::new(
                        "determinism",
                        "",
                        format!("Case files differ: {ha} ≠ {hb}"),
                    ));
                }
            }
            (Err(e), _, _, _) | (_, Err(e), _, _) => issues.push(Issue::new("determinism", "", e)),
            _ => issues.push(Issue::new("determinism", "", "case file not readable")),
        }
    } else {
        issues.push(Issue::new("determinism", "", "no fixture"));
    }
    rep.push(check("determinism", issues, serde_json::Value::Null));

    // PII gate
    let mut hits = Vec::new();
    for f in &d.fixtures {
        hits.extend(pii_scan_file(&opts.catalog_root.join(f), f));
    }
    for root in &roots {
        for p in walk_files(root) {
            let rel = p
                .strip_prefix(opts.catalog_root)
                .unwrap_or(&p)
                .display()
                .to_string();
            if !d.fixtures.iter().any(|f| opts.catalog_root.join(f) == p) {
                hits.extend(pii_scan_file(&p, &rel));
            }
        }
    }
    for t in &d.ground_truth {
        if let Ok(text) = std::fs::read_to_string(opts.catalog_root.join(t)) {
            hits.extend(scan_text(&text, t));
        }
    }
    let issues: Vec<Issue> = hits
        .iter()
        .map(|h| Issue::new("pii", &h.location, format!("{}: {}", h.kind, h.value)))
        .collect();
    rep.push(check("pii", issues, serde_json::Value::Null));
    rep._tmp = Some(tmp);
    rep
}

/// Does a SQLite variant return every column that `fields` read? If one is missing for a
/// `nullable` field, it would otherwise silently be NULL everywhere.
fn variant_column_issues(
    d: &flown6_catalog::Description,
    root: &Path,
    path: &str,
    name: &str,
) -> Vec<Issue> {
    if d.source.kind != flown6_catalog::SourceKind::Sqlite {
        return Vec::new();
    }
    let Some(query) = d
        .source
        .variants
        .iter()
        .find(|v| v.name == name)
        .and_then(|v| v.query.as_deref())
    else {
        return Vec::new();
    };
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        root.join(path),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return Vec::new();
    };
    let Ok(st) = conn.prepare(query.trim().trim_end_matches(';').trim()) else {
        return Vec::new();
    };
    let columns: Vec<&str> = st.column_names().collect();
    d.fields
        .iter()
        .filter(|(_, f)| !columns.contains(&f.from.as_str()) && !f.from.starts_with('$'))
        .filter(|(_, f)| {
            !d.source
                .decode
                .contains_key(f.from.split('.').next().unwrap_or(""))
        })
        .map(|(field, f)| {
            Issue::new(
                "fixture",
                format!("source.variants.{name}"),
                format!(
                    "Field `{field}`: column `{}` missing from the result",
                    f.from
                ),
            )
        })
        .collect()
}

/// Ground truth comparison; returns (number of satisfied rows, findings).
pub fn check_truth(
    d: &flown6_catalog::Description,
    entries: &[TruthEntry],
    artifacts: &[&RunArtifact],
) -> (usize, Vec<Issue>) {
    let mut issues = Vec::new();
    let mut ok = 0;
    for (n, e) in entries.iter().enumerate() {
        let at = format!("truth[{n}]");
        if e.status.as_deref() == Some("draft") {
            issues.push(Issue::new(
                "ground_truth",
                &at,
                "row is draft (not confirmed)",
            ));
            continue;
        }
        let tol = i128::from(e.tolerance_s.unwrap_or(0));
        let hits: Vec<&&RunArtifact> = artifacts
            .iter()
            .filter(|a| {
                e.matcher.iter().all(|(k, v)| {
                    a.data
                        .get(k)
                        .is_some_and(|got| values_equal(d, k, got, v, tol))
                })
            })
            .collect();
        if !e.expect_types.is_empty() {
            if hits.is_empty() {
                issues.push(Issue::new("ground_truth", &at, "no artifact matches match"));
                continue;
            }
            let mut line_ok = true;
            for (field, ty) in &e.expect_types {
                let nullable = d.fields.get(field).is_some_and(|f| f.nullable);
                for a in &hits {
                    match a.data.get(field) {
                        None => {
                            issues.push(Issue::new(
                                "ground_truth",
                                &at,
                                format!("Field `{field}` missing"),
                            ));
                            line_ok = false;
                            break;
                        }
                        Some(v) if v.is_null() && nullable => {}
                        Some(v) => {
                            if !type_matches(ty, v) {
                                issues.push(Issue::new(
                                    "ground_truth",
                                    &at,
                                    format!(
                                        "Field `{field}`: expected type {ty}, found {}",
                                        json_type(v)
                                    ),
                                ));
                                line_ok = false;
                                break;
                            }
                        }
                    }
                }
            }
            if line_ok {
                ok += 1;
            }
            continue;
        }
        match hits.len() {
            0 => issues.push(Issue::new("ground_truth", &at, "no artifact matches match")),
            1 => {
                let a = hits[0];
                let mut line_ok = true;
                for (k, want) in &e.expect {
                    match a.data.get(k) {
                        Some(got) if values_equal(d, k, got, want, tol) => {}
                        Some(got) => {
                            issues.push(Issue::new(
                                "ground_truth",
                                &at,
                                format!("`{k}`: expected {want}, found {got}"),
                            ));
                            line_ok = false;
                        }
                        None => {
                            issues.push(Issue::new(
                                "ground_truth",
                                &at,
                                format!("`{k}` missing from the artifact"),
                            ));
                            line_ok = false;
                        }
                    }
                }
                if line_ok {
                    ok += 1;
                }
            }
            n => issues.push(Issue::new(
                "ground_truth",
                &at,
                format!("match is not unique ({n} artifacts)"),
            )),
        }
    }
    (ok, issues)
}

fn json_type(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        serde_json::Value::Number(_) => "float",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "list",
        serde_json::Value::Object(_) => "object",
    }
}

fn type_matches(ty: &str, v: &serde_json::Value) -> bool {
    match ty {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "float" => v.is_number(),
        "boolean" => v.is_boolean(),
        "datetime" => v
            .as_str()
            .is_some_and(|s| crate::time::parse_iso(s).is_ok()),
        "blob" => v.get("len").is_some() && v.get("sha256").is_some(),
        "media_ref" => {
            v.is_string()
                || v.get("sha256").is_some()
                || v.as_array()
                    .is_some_and(|a| a.iter().all(|x| x.is_string()))
        }
        "json" => !v.is_null(),
        _ => false,
    }
}

/// Comparison with field semantics: datetime to the second (± tolerance), otherwise exact.
pub fn values_equal(
    d: &flown6_catalog::Description,
    field: &str,
    got: &serde_json::Value,
    want: &serde_json::Value,
    tol_s: i128,
) -> bool {
    let is_dt = d
        .fields
        .get(field)
        .is_some_and(|f| f.ty == FieldType::Datetime);
    if is_dt {
        let (Some(g), Some(w)) = (got.as_str(), want.as_str()) else {
            return got == want;
        };
        let (Ok((gn, go)), Ok((wn, wo))) = (crate::time::parse_iso(g), crate::time::parse_iso(w))
        else {
            return g == w;
        };
        let gs = (gn - i128::from(go.unwrap_or(0)) * 1_000_000_000).div_euclid(1_000_000_000);
        let ws = (wn - i128::from(wo.unwrap_or(0)) * 1_000_000_000).div_euclid(1_000_000_000);
        return (gs - ws).abs() <= tol_s;
    }
    // Integers exactly: as f64, 64-bit IDs and WebKit time values above 2^53 would collide.
    let int = |n: &serde_json::Number| {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
    };
    match (got, want) {
        (serde_json::Value::Number(a), serde_json::Value::Number(b)) => match (int(a), int(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a.as_f64() == b.as_f64(),
        },
        (serde_json::Value::String(a), serde_json::Value::Number(b)) => a == &b.to_string(),
        _ => got == want,
    }
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut items: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    items.sort();
    for p in items {
        if p.is_symlink() {
            continue;
        }
        if p.is_dir() {
            out.extend(walk_files(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// PII scan of a file: SQLite and tree formats are read structurally, otherwise bytes.
pub fn pii_scan_file(path: &Path, location: &str) -> Vec<PiiHit> {
    let Ok(data) = std::fs::read(path) else {
        return Vec::new();
    };
    if data.starts_with(b"SQLite format 3\0") {
        return pii_scan_sqlite(path, location).unwrap_or_else(|_| scan_bytes(&data, location));
    }
    let tree = if data.starts_with(b"bplist") || data.windows(6).take(256).any(|w| w == b"<plist") {
        crate::extract::plist::parse_plist(&data).ok()
    } else if data.trim_ascii_start().starts_with(b"{") || data.trim_ascii_start().starts_with(b"[")
    {
        crate::extract::tree::parse_json(&data).ok()
    } else {
        None
    };
    match tree {
        Some(t) => {
            let mut hits = Vec::new();
            pii_scan_value(&t, location, &mut hits);
            hits
        }
        None => scan_bytes(&data, location),
    }
}

fn is_lat(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "lat" || n.contains("latitude") || n.ends_with("_lat") || n.starts_with("lat_")
}

fn is_lon(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "lon"
        || n == "lng"
        || n.contains("longitude")
        || n.ends_with("_lon")
        || n.ends_with("_lng")
        || n.starts_with("lon_")
}

fn pii_scan_value(v: &Value, location: &str, hits: &mut Vec<PiiHit>) {
    match v {
        Value::Text(s) => hits.extend(scan_text(s, location)),
        Value::Bytes(b) => hits.extend(scan_bytes(b, location)),
        Value::Proto(crate::proto::Proto::Len { bytes, .. }) => {
            hits.extend(scan_bytes(bytes, location))
        }
        Value::List(l) => l.iter().for_each(|x| pii_scan_value(x, location, hits)),
        Value::Map(m) => {
            let num = |k: fn(&str) -> bool| {
                m.iter()
                    .find(|(name, _)| k(name))
                    .and_then(|(_, v)| match v {
                        Value::Float(f) => Some(*f),
                        Value::Int(i) => Some(*i as f64),
                        _ => None,
                    })
            };
            if let (Some(la), Some(lo)) = (num(is_lat), num(is_lon))
                && coordinate_leaks(la, lo)
            {
                hits.push(PiiHit {
                    kind: "gps",
                    value: format!("{la}, {lo}"),
                    location: location.to_string(),
                });
            }
            for x in m.values() {
                pii_scan_value(x, location, hits);
            }
        }
        _ => {}
    }
}

fn pii_scan_sqlite(path: &Path, location: &str) -> Result<Vec<PiiHit>, rusqlite::Error> {
    // Drive, UNC and verbatim (`\\?\`) paths encoded correctly; `format!("file:{}")` breaks on them.
    let uri = flown6_case::fall::sqlite_uri(path, true);
    let conn = rusqlite::Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )?;
    let tables: Vec<String> = {
        let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    let mut hits = Vec::new();
    for t in tables {
        let Ok(mut st) = conn.prepare(&format!("SELECT * FROM \"{}\"", t.replace('"', "\"\"")))
        else {
            continue;
        };
        let names: Vec<String> = st.column_names().map(str::to_string).collect();
        let lat_i = names.iter().position(|n| is_lat(n));
        let lon_i = names.iter().position(|n| is_lon(n));
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let loc = format!("{location}:{t}");
            for i in 0..names.len() {
                match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Text(s) => {
                        hits.extend(scan_text(&String::from_utf8_lossy(s), &loc))
                    }
                    rusqlite::types::ValueRef::Blob(b) => hits.extend(scan_bytes(b, &loc)),
                    _ => {}
                }
            }
            if let (Some(a), Some(b)) = (lat_i, lon_i) {
                let (la, lo): (Option<f64>, Option<f64>) = (r.get(a).ok(), r.get(b).ok());
                if let (Some(la), Some(lo)) = (la, lo)
                    && coordinate_leaks(la, lo)
                {
                    hits.push(PiiHit {
                        kind: "gps",
                        value: format!("{la}, {lo}"),
                        location: loc.clone(),
                    });
                }
            }
        }
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datetime_comparison_on_the_second() {
        let d = flown6_catalog::parse_yaml(
            r#"
schema: 1
id: android/x.y/z
version: 1
app: { package: x.y, versions: [] }
platform: android
category: other
source: { kind: file, path_glob: "a" }
fields:
  t: { from: mtime, type: datetime, format: unix_s, tz: utc }
fixtures: [fixtures/x.y/1/a]
ground_truth: [truth/x.y/1/truth.jsonl]
"#,
        )
        .expect("yaml");
        let got = serde_json::json!("2026-10-20T14:03:12.900Z");
        assert!(values_equal(
            &d,
            "t",
            &got,
            &serde_json::json!("2026-10-20T14:03:12Z"),
            0
        ));
        assert!(!values_equal(
            &d,
            "t",
            &got,
            &serde_json::json!("2026-10-20T14:03:13Z"),
            0
        ));
        assert!(values_equal(
            &d,
            "t",
            &got,
            &serde_json::json!("2026-10-20T16:04:00+02:00"),
            90
        ));
        // Numbers: large integers exactly, integer vs. float by value.
        assert!(!values_equal(
            &d,
            "n",
            &serde_json::json!(9_007_199_254_740_993_i64),
            &serde_json::json!(9_007_199_254_740_992_i64),
            0
        ));
        assert!(values_equal(
            &d,
            "n",
            &serde_json::json!(13_390_000_000_000_001_i64),
            &serde_json::json!(13_390_000_000_000_001_i64),
            0
        ));
        assert!(values_equal(
            &d,
            "n",
            &serde_json::json!(3),
            &serde_json::json!(3.0),
            0
        ));
        assert!(!values_equal(
            &d,
            "n",
            &serde_json::json!(u64::MAX),
            &serde_json::json!(-1),
            0
        ));
    }
}
