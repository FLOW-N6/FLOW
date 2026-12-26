//! `flowN6 export --format html`: static viewer with sql.js.
//!
//! Result in `out/`:
//! - `index.html` – frontend, CSS, fonts and sql.js (incl. WebAssembly as Base64) inline;
//!   no external requests.
//! - `case.db` – byte-identical copy of the case file; sql.js loads it via relative `fetch`.
//!   From `file://` not all browsers allow this (Chrome/Edge block `fetch` on
//!   `file://`, Firefox allows it for files in the same directory). Then the page offers a
//!   drag-and-drop/file picker loader for `case.db`; alternatively serve the folder via any
//!   local web server.
//! - `media/<sha256>.bin` – media from the media store up to the size limit (default 50 MB per
//!   file); larger, missing and hash-set-blocked media only as hash and path. The neutral
//!   extension matters: on `file://` the browser picks the type from the extension and ignores
//!   `download`, so an evidence file opened directly must never be taken for an HTML page.
//!   Exports up to 2026-11 wrote `media/<sha256>` and carry their own viewer for that name.
//!   Every copy is re-hashed while it is written; a medium whose bytes do not match its SHA-256
//!   (damaged store) is not taken over and is listed as `damaged`.
//! - `SHA256SUMS.txt` – SHA-256 of every file of the export (`sha256sum -c SHA256SUMS.txt`).
//! - `notes.json` – tags, notes and bookmarks from the sidecar (displayed read-only). Old
//!   targets `a:<id>` appear there as `r:<record_key>` if their row numbers belong to this
//!   case file (ADR 0012); the sidecar itself stays unchanged. Plus the lists of
//!   list matching (ADR 0019) with their hits, but without their entries and without the path of
//!   the source file; files hit by a list with the effect "Block" are not copied.
//!   `index.html` carries the same snapshot packed (assignments grouped per tag, comment texts
//!   once each; [`pack_notes`]), not a second copy of the file.

use crate::ViewError;
use crate::assets;
use crate::catalog::{self, CaseCatalog};
use crate::state::load_hashsets;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_MEDIA_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct HtmlExportOptions {
    /// Size limit per media file; above it only hash and path.
    pub max_media_bytes: u64,
    /// Media store (default: `case.media/` next to the case file).
    pub store: Option<PathBuf>,
    /// Sidecar (default: `case.notes.db` next to the case file).
    pub notes: Option<PathBuf>,
    /// Additional hash set; `<case>.hashset.txt` is always taken into account, if present.
    pub hashset: Option<PathBuf>,
}

impl Default for HtmlExportOptions {
    fn default() -> Self {
        HtmlExportOptions {
            max_media_bytes: DEFAULT_MAX_MEDIA_BYTES,
            store: None,
            notes: None,
            hashset: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlExportReport {
    pub index: PathBuf,
    pub case_db: PathBuf,
    pub case_sha256: String,
    pub media_dir: PathBuf,
    pub media_copied: usize,
    pub media_bytes: u64,
    pub media_too_large: Vec<String>,
    pub media_missing: Vec<String>,
    pub media_blocked: Vec<String>,
    /// Media in the store whose content does not match their SHA-256: not copied.
    pub media_damaged: Vec<String>,
    pub notes_exported: bool,
    /// `SHA256SUMS.txt`: SHA-256 of every file of the export.
    pub manifest: PathBuf,
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn asset(path: &str) -> Result<Vec<u8>, ViewError> {
    assets::get(path)
        .ok_or_else(|| ViewError::Other(format!("Front-end file missing from this build: {path}")))
}

fn asset_text(path: &str) -> Result<String, ViewError> {
    String::from_utf8(asset(path)?).map_err(|_| ViewError::Other(format!("{path} is not UTF-8")))
}

/// Replaces `url(/…)` references in the CSS with data: URIs from the embedded files.
fn inline_css_urls(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(i) = rest.find("url(") {
        out.push_str(&rest[..i + 4]);
        rest = &rest[i + 4..];
        let Some(end) = rest.find(')') else { break };
        let raw = rest[..end].trim();
        let unquoted = raw.trim_matches(|c| c == '\'' || c == '"');
        let local = unquoted
            .strip_prefix('/')
            .or_else(|| unquoted.strip_prefix("./"));
        match local.and_then(|p| assets::get(p).map(|d| (p, d))) {
            Some((p, data)) => out.push_str(&format!(
                "\"data:{};base64,{}\"",
                assets::mime_for(p).split(';').next().unwrap_or(""),
                base64(&data)
            )),
            None => out.push_str(raw),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let i = tag.find(&key)? + key.len();
    let j = tag[i..].find('"')?;
    Some(&tag[i..i + j])
}

/// Builds the standalone `index.html`: scripts, styles, favicon inline; preloads removed.
/// The export uses the single-script build in `dist/export` (the app itself is split into chunks that
/// load on demand, which a file:// page cannot do); its script and style are under `export/`, fonts,
/// languages and the WebAssembly come from the main build. Older builds without it: the main page.
const EXPORT_DIR: &str = "export/";

fn export_asset_text(path: &str) -> Result<String, ViewError> {
    match assets::get(&format!("{EXPORT_DIR}{path}")) {
        Some(_) => asset_text(&format!("{EXPORT_DIR}{path}")),
        None => asset_text(path),
    }
}

pub fn standalone_index(export_json: &Value) -> Result<String, ViewError> {
    let html = export_asset_text("index.html")?;
    let mut out = String::with_capacity(html.len() * 4);
    let mut module_js = String::new();
    let mut rest = html.as_str();
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[..=close];
        let lower = tag.to_ascii_lowercase();
        if lower.starts_with("<script") && attr(tag, "src").is_some() {
            let src = attr(tag, "src")
                .unwrap_or("")
                .trim_start_matches('/')
                .to_string();
            let end = rest
                .find("</script>")
                .map(|e| e + "</script>".len())
                .unwrap_or(close + 1);
            module_js.push_str(&export_asset_text(&src)?);
            module_js.push('\n');
            rest = &rest[end..];
            continue;
        }
        if lower.starts_with("<link") {
            let rel = attr(tag, "rel").unwrap_or("");
            let href = attr(tag, "href")
                .unwrap_or("")
                .trim_start_matches('/')
                .to_string();
            match rel {
                "stylesheet" => out.push_str(&format!(
                    "<style>{}</style>",
                    inline_css_urls(&export_asset_text(&href)?)
                )),
                "icon" => {
                    if let Some(data) = assets::get(&href) {
                        out.push_str(&format!(
                            "<link rel=\"icon\" href=\"data:{};base64,{}\">",
                            assets::mime_for(&href),
                            base64(&data)
                        ));
                    }
                }
                _ => {} // modulepreload, preload: dropped
            }
            rest = &rest[close + 1..];
            continue;
        }
        if lower.starts_with("</head") {
            let csp = "default-src 'none'; script-src 'unsafe-inline' 'wasm-unsafe-eval'; worker-src blob:; style-src 'unsafe-inline'; \
                       img-src 'self' data: blob: file:; media-src 'self' blob: file:; font-src data:; connect-src 'self' file: blob: data:; \
                       base-uri 'none'; form-action 'none'";
            out.push_str(&format!(
                "<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">"
            ));
        }
        out.push_str(tag);
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    let json = script_json(export_json)?;
    let wasm = base64(&asset("sqljs/sql-wasm.wasm")?);
    // Language and help files (`i18n/<code>.json`, `help/<code>.json`) inline, so the offline
    // viewer can switch languages without fetching anything.
    let mut lang_files = String::new();
    for name in crate::assets::Assets::iter() {
        let Some((dir, file)) = name.split_once('/') else {
            continue;
        };
        let Some(code) = file.strip_suffix(".json") else {
            continue;
        };
        if (dir == "i18n" || dir == "help") && !code.contains('/') {
            let value: Value = serde_json::from_str(&asset_text(&name)?)
                .map_err(|e| ViewError::Other(format!("{name}: {e}")))?;
            lang_files.push_str(&format!(
                "<script id=\"flown6-{dir}-{code}\" type=\"application/json\">{}</script>\n",
                // Every `<` escaped like the export data ([`script_json`]); `\/` is the same
                // character in JSON: no "https://" in the export (it must stay offline, test
                // `html_writes_static_viewer`).
                script_json(&value)?.replace("https://", "https:\\/\\/")
            ));
        }
    }
    let scripts = format!(
        "<script id=\"flown6-export\" type=\"application/json\">{json}</script>\n\
         <script id=\"flown6-sqljs-wasm\" type=\"application/octet-stream\">{wasm}</script>\n\
         {lang_files}<script type=\"module\">{}</script>\n",
        escape_script_end(&module_js)
    );
    match out.rfind("</body>") {
        Some(i) => out.insert_str(i, &scripts),
        None => out.push_str(&scripts),
    }
    Ok(out)
}

/// Inline JavaScript: every `</script` in any letter case becomes `<\/script` (the HTML parser
/// ends the element on `</SCRIPT` too; in JavaScript strings and regular expressions `\/` is `/`).
fn escape_script_end(js: &str) -> String {
    const END: &[u8] = b"</script";
    let b = js.as_bytes();
    let mut out = String::with_capacity(js.len());
    let mut last = 0;
    let mut i = 0;
    while i + END.len() <= b.len() {
        if b[i..i + END.len()].eq_ignore_ascii_case(END) {
            out.push_str(&js[last..i + 1]);
            out.push('\\');
            last = i + 1;
            i += END.len();
        } else {
            i += 1;
        }
    }
    out.push_str(&js[last..]);
    out
}

/// JSON for a `<script type="application/json">`: every `<` as `<`. Escaping only `</`
/// is not enough: `<!--` followed by `<script` in a value (title, note, tag name) switches the
/// HTML parser so that the next `</script>` no longer ends the element; the following
/// scripts of the page would then be read as text and the export would stay empty.
fn script_json(v: &Value) -> Result<String, ViewError> {
    Ok(serde_json::to_string(v)
        .map_err(|e| ViewError::Other(e.to_string()))?
        .replace('<', "\\u003c"))
}

/// Reads the sidecar without changing it (for the export, read-only).
pub fn notes_snapshot(path: &Path) -> Result<Option<Value>, ViewError> {
    if !path.is_file() {
        return Ok(None);
    }
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let rows = |sql: &str,
                f: &dyn Fn(&rusqlite::Row) -> rusqlite::Result<Value>|
     -> Result<Vec<Value>, ViewError> {
        let mut st = c.prepare(sql)?;
        let v = st.query_map([], |r| f(r))?.collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    };
    let tags = rows("SELECT id, name, color FROM tags ORDER BY name", &|r| {
        Ok(
            json!({ "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "color": r.get::<_, String>(2)? }),
        )
    })?;
    let links = rows(
        "SELECT target, tag_id FROM tag_links ORDER BY target, tag_id",
        &|r| Ok(json!({ "target": r.get::<_, String>(0)?, "tagId": r.get::<_, i64>(1)? })),
    )?;
    let notes = rows(
        "SELECT id, target, text, author, created_at, tag_id FROM notes ORDER BY created_at, id",
        &|r| {
            Ok(
                json!({ "id": r.get::<_, i64>(0)?, "target": r.get::<_, String>(1)?, "text": r.get::<_, String>(2)?, "author": r.get::<_, String>(3)?, "createdAt": r.get::<_, i64>(4)?, "tagId": r.get::<_, Option<i64>>(5)? }),
            )
        },
    )?;
    let bookmarks = rows(
        "SELECT target FROM bookmarks ORDER BY created_at, target",
        &|r| Ok(json!(r.get::<_, String>(0)?)),
    )?;
    let table = |t: &str| -> bool {
        c.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [t],
            |_| Ok(()),
        )
        .is_ok()
    };
    // List matching: lists without entries and without source path, hits as compact rows.
    let (lists, list_hits, list_file_hits) = if table("lists")
        && table("list_hits")
        && table("list_file_hits")
    {
        let lists = rows(
            &format!(
                "SELECT {} FROM lists ORDER BY id",
                flown6_case::lists::LIST_COLS
            ),
            &|r| {
                let mut l = flown6_case::lists::list_info(r)?;
                l.source = None;
                Ok(serde_json::to_value(l).unwrap_or(Value::Null))
            },
        )?;
        let hits = rows(
            "SELECT list_id, record_key, value, category, distance FROM list_hits ORDER BY list_id, record_key, value",
            &|r| {
                Ok(json!([
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?
                ]))
            },
        )?;
        let files = rows(
            "SELECT list_id, sha256, value, category, label, distance FROM list_file_hits ORDER BY list_id, sha256, value",
            &|r| {
                Ok(json!([
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<i64>>(5)?
                ]))
            },
        )?;
        (lists, hits, files)
    } else {
        (vec![], vec![], vec![])
    };
    // Curation of relations (ADR 0030): applied read-only in the export.
    let relations = if table("relation_entities")
        && table("relation_merges")
        && table("relation_hidden_links")
    {
        json!({
            "entities": rows(
                "SELECT entity_id, label, focus, note FROM relation_entities ORDER BY entity_id",
                &|r| Ok(json!({ "id": r.get::<_, String>(0)?, "label": r.get::<_, Option<String>>(1)?, "focus": r.get::<_, Option<String>>(2)?, "note": r.get::<_, String>(3)? })),
            )?,
            "merges": rows(
                "SELECT member_id, target_id FROM relation_merges ORDER BY member_id",
                &|r| Ok(json!({ "member": r.get::<_, String>(0)?, "target": r.get::<_, Option<String>>(1)? })),
            )?,
            "hidden": rows(
                "SELECT a, b FROM relation_hidden_links ORDER BY a, b",
                &|r| Ok(json!({ "a": r.get::<_, String>(0)?, "b": r.get::<_, String>(1)? })),
            )?,
        })
    } else {
        json!({ "entities": [], "merges": [], "hidden": [] })
    };
    let meta = |k: &str| -> Option<String> {
        c.query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get(0))
            .ok()
    };
    let case_sha = meta("case_sha256");
    let legacy_case = meta("legacy_case_sha256").or_else(|| case_sha.clone());
    Ok(Some(
        json!({ "boundCase": case_sha, "legacyCase": legacy_case, "tags": tags, "links": links, "notes": notes, "bookmarks": bookmarks, "lists": lists, "listHits": list_hits, "listFileHits": list_file_hits, "relations": relations }),
    ))
}

/// Rewrites old targets `a:<id>` to `r:<record_key>` in the snapshot, like the viewer on
/// opening: only if the row numbers belong to this case file, otherwise they stay
/// unassigned.
fn migrate_snapshot(n: &mut Value, case: &Connection, case_sha256: &str) -> Result<(), ViewError> {
    use flown6_case::notes::{artifact_of, record_target};
    if n["legacyCase"].as_str() != Some(case_sha256) {
        return Ok(());
    }
    let mut st = case.prepare("SELECT record_key FROM artifacts WHERE id = ?1")?;
    let mut map = |t: &str| -> Result<Option<String>, ViewError> {
        let Some(id) = artifact_of(t) else {
            return Ok(None);
        };
        Ok(st
            .query_row([id], |r| r.get::<_, String>(0))
            .ok()
            .map(|k| record_target(&k)))
    };
    for list in ["links", "notes"] {
        if let Some(items) = n[list].as_array_mut() {
            for it in items {
                if let Some(new) = map(it["target"].as_str().unwrap_or(""))? {
                    it["target"] = json!(new);
                }
            }
        }
    }
    if let Some(items) = n["bookmarks"].as_array_mut() {
        for it in items {
            if let Some(new) = map(it.as_str().unwrap_or(""))? {
                *it = json!(new);
            }
        }
    }
    Ok(())
}

/// The sidecar snapshot as embedded in `index.html` (format 1 still): `links` and `notes` are
/// empty there and come packed in `packed` (read by `web/src/adapter/sqljs.ts`):
/// - `linksByTag`: `[[tagId, [target, …]], …]`,
/// - `texts`: the distinct comment texts, `notes`: `[[id, target, text index, author, createdAt,
///   tagId], …]`.
///
/// A bulk tagging leaves millions of assignments, often with one comment text: as objects they
/// repeated their field names (and the text) millions of times, next to the same data in
/// `notes.json`.
fn pack_notes(n: &Value) -> Value {
    let mut by_tag: Vec<(i64, Vec<&str>)> = vec![];
    let mut tag_pos: HashMap<i64, usize> = HashMap::new();
    for l in n["links"].as_array().into_iter().flatten() {
        let (Some(target), Some(tag)) = (l["target"].as_str(), l["tagId"].as_i64()) else {
            continue;
        };
        let i = *tag_pos.entry(tag).or_insert_with(|| {
            by_tag.push((tag, vec![]));
            by_tag.len() - 1
        });
        by_tag[i].1.push(target);
    }
    let mut texts: Vec<&str> = vec![];
    let mut text_pos: HashMap<&str, usize> = HashMap::new();
    let mut rows = vec![];
    for x in n["notes"].as_array().into_iter().flatten() {
        let text = x["text"].as_str().unwrap_or("");
        let i = *text_pos.entry(text).or_insert_with(|| {
            texts.push(text);
            texts.len() - 1
        });
        rows.push(json!([
            x["id"],
            x["target"],
            i,
            x["author"],
            x["createdAt"],
            x["tagId"]
        ]));
    }
    let mut out = Map::new();
    if let Some(o) = n.as_object() {
        for (k, v) in o {
            if k != "links" && k != "notes" {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out.insert("links".into(), json!([]));
    out.insert("notes".into(), json!([]));
    out.insert(
        "packed".into(),
        json!({ "linksByTag": by_tag, "texts": texts, "notes": rows }),
    );
    Value::Object(out)
}

/// File name of a medium in the export's `media/` folder (same name in `web/src/adapter/sqljs.ts`).
pub fn export_media_name(sha: &str) -> String {
    format!("{sha}.bin")
}

pub fn export_html(
    case: &Path,
    out_dir: &Path,
    opts: HtmlExportOptions,
) -> Result<HtmlExportReport, ViewError> {
    let conn = flown6_case::open_read_only(case)?;
    let catalog = CaseCatalog::load(&conn)?;
    let case_sha256 = flown6_case::file_sha256(case)?;
    std::fs::create_dir_all(out_dir)?;
    let case_db = out_dir.join("case.db");
    if case_db.exists() && std::fs::canonicalize(&case_db)? == std::fs::canonicalize(case)? {
        return Err(ViewError::Input(
            "The destination directory contains the case file itself; please choose a different directory."
                .into(),
        ));
    }

    let mut counts = HashMap::new();
    {
        let mut s = conn.prepare("SELECT description_id, count(*) FROM artifacts GROUP BY 1")?;
        for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (k, v) = r?;
            counts.insert(k, v);
        }
    }

    // Sidecar (read-only)
    let notes_path = opts
        .notes
        .clone()
        .unwrap_or_else(|| flown6_case::store::default_notes(case));
    let mut notes = notes_snapshot(&notes_path)?;
    if let Some(n) = notes.as_mut() {
        migrate_snapshot(n, &conn, &case_sha256)?;
    }
    // Files hit by a list with the effect "Block" (ADR 0019).
    let list_blocked: std::collections::HashSet<String> = notes
        .as_ref()
        .map(|n| {
            let block: std::collections::HashSet<i64> = n["lists"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|l| l["policy"] == "block")
                .filter_map(|l| l["id"].as_i64())
                .collect();
            n["listFileHits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|h| h[0].as_i64().is_some_and(|id| block.contains(&id)))
                .filter_map(|h| h[1].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    // Media
    let store = opts
        .store
        .clone()
        .unwrap_or_else(|| flown6_case::store::default_store(case));
    let media_store = flown6_case::store::MediaStore::new(&store);
    let (hashset, hashset_sources) = load_hashsets(case, opts.hashset.as_deref())?;
    let media_dir = out_dir.join("media");
    let mut manifest = Map::new();
    let mut report = HtmlExportReport {
        index: out_dir.join("index.html"),
        case_db: case_db.clone(),
        case_sha256: case_sha256.clone(),
        media_dir: media_dir.clone(),
        media_copied: 0,
        media_bytes: 0,
        media_too_large: vec![],
        media_missing: vec![],
        media_blocked: vec![],
        media_damaged: vec![],
        notes_exported: false,
        manifest: out_dir.join(MANIFEST_FILE),
    };
    // Files of the export with SHA-256 (relative path → hash), for `SHA256SUMS.txt`.
    let mut sums: std::collections::BTreeMap<String, String> = Default::default();
    {
        let mut s = conn.prepare("SELECT sha256, md5, size FROM media ORDER BY sha256")?;
        let rows = s
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (sha, md5, size) in rows {
            let state = if hashset.contains(&sha)
                || hashset.contains(&md5)
                || list_blocked.contains(&sha)
            {
                report.media_blocked.push(sha.clone());
                "blocked"
            } else if size < 0 || size as u64 > opts.max_media_bytes {
                report.media_too_large.push(sha.clone());
                "too_large"
            } else {
                // The name of the copy comes from the case file: only a real hash, never a
                // path (a crafted case file must not write outside the export folder).
                // Checked before the store is asked, which builds a path from it.
                match Some(&sha)
                    .filter(|s| crate::media::valid_sha(s))
                    .and_then(|s| media_store.locate(s))
                {
                    Some(src) => {
                        std::fs::create_dir_all(&media_dir)?;
                        // Folder or ZIP (ADR 0036): exactly the media item's bytes, re-hashed
                        // while copying; a damaged store never hands over foreign bytes.
                        let name = export_media_name(&sha);
                        let dst = media_dir.join(&name);
                        let (n, got) = copy_hashed(&mut src.open()?, &dst)?;
                        if got == sha {
                            report.media_bytes += n;
                            report.media_copied += 1;
                            sums.insert(format!("media/{name}"), got);
                            "file"
                        } else {
                            std::fs::remove_file(&dst)?;
                            report.media_damaged.push(sha.clone());
                            "damaged"
                        }
                    }
                    None => {
                        report.media_missing.push(sha.clone());
                        "missing"
                    }
                }
            };
            manifest.insert(sha, json!(state));
        }
    }

    if let Some(n) = &notes {
        let bytes = serde_json::to_vec_pretty(n).map_err(|e| ViewError::Other(e.to_string()))?;
        std::fs::write(out_dir.join("notes.json"), &bytes)?;
        sums.insert("notes.json".into(), flown6_catalog::sha256_hex(&bytes));
        report.notes_exported = true;
    }

    let export = json!({
        "format": 1,
        "caseFile": "case.db",
        "caseName": case.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "caseSha256": case_sha256,
        "descriptions": catalog.descriptions_json(&counts),
        "groups": catalog::groups_json(),
        // `notes.json` next to it is the full snapshot; the page carries it packed.
        "notes": notes.as_ref().map(pack_notes),
        "media": manifest,
        "maxMediaBytes": opts.max_media_bytes,
        "hashset": { "count": hashset.len(), "sources": hashset_sources.iter().map(|p| p.display().to_string()).collect::<Vec<_>>() },
        "version": env!("CARGO_PKG_VERSION"),
    });
    drop(conn);
    // The copy must be the case file that was described above (hash, counts, notes binding).
    let (_, copied) = copy_hashed(&mut std::fs::File::open(case)?, &case_db)?;
    if copied != case_sha256 {
        let _ = std::fs::remove_file(&case_db);
        return Err(ViewError::Other(format!(
            "The case file changed during the export (SHA-256 {case_sha256} before, {copied} in the copy); export aborted"
        )));
    }
    sums.insert("case.db".into(), copied);
    let index = standalone_index(&export)?;
    std::fs::write(&report.index, &index)?;
    sums.insert(
        "index.html".into(),
        flown6_catalog::sha256_hex(index.as_bytes()),
    );
    remove_earlier(out_dir, &sums)?;
    let mut text = String::new();
    for (path, sha) in &sums {
        text.push_str(&format!("{sha}  {path}\n"));
    }
    std::fs::write(&report.manifest, text)?;
    Ok(report)
}

/// Checksum file of the HTML export (same format as in the portable case).
pub const MANIFEST_FILE: &str = "SHA256SUMS.txt";

/// Removes what an earlier export into the same folder wrote and this one did not (`sums`): media
/// blocked or left out since, the annotations of an export with sidecar. Only files that are
/// provably from the exporter: a medium whose content has the SHA-256 of its name, `notes.json`
/// with the hash in the earlier [`MANIFEST_FILE`]. Everything else in the folder stays.
fn remove_earlier(
    out_dir: &Path,
    sums: &std::collections::BTreeMap<String, String>,
) -> Result<(), ViewError> {
    let is = |p: &Path, sha: &str| {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
            && flown6_case::file_sha256(p).is_ok_and(|s| s.eq_ignore_ascii_case(sha))
    };
    let mut stale = vec![];
    for f in std::fs::read_dir(out_dir.join("media"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = f.file_name().to_string_lossy().into_owned();
        if let Some(sha) = name.strip_suffix(".bin")
            && crate::media::valid_sha(sha)
            && !sums.contains_key(&format!("media/{name}"))
            && is(&f.path(), sha)
        {
            stale.push(f.path());
        }
    }
    let notes = out_dir.join("notes.json");
    if !sums.contains_key("notes.json")
        && let Ok(old) = std::fs::read_to_string(out_dir.join(MANIFEST_FILE))
        && let Some(sha) = old.lines().find_map(|l| l.strip_suffix("  notes.json"))
        && is(&notes, sha)
    {
        stale.push(notes);
    }
    for p in stale {
        std::fs::remove_file(p)?;
    }
    Ok(())
}

/// Copies `src` to `dst` and returns size and SHA-256 of the bytes written.
fn copy_hashed(src: &mut impl std::io::Read, dst: &Path) -> Result<(u64, String), ViewError> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::fs::File::create(dst)?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        let got = src.read(&mut buf)?;
        if got == 0 {
            break;
        }
        hasher.update(&buf[..got]);
        out.write_all(&buf[..got])?;
        n += got as u64;
    }
    out.flush()?;
    Ok((n, flown6_catalog::hex(&hasher.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_end_escaped_in_any_case() {
        assert_eq!(
            escape_script_end("a</script>b</SCRIPT>c</Script d</scrip"),
            "a<\\/script>b<\\/SCRIPT>c<\\/Script d</scrip"
        );
        assert_eq!(escape_script_end("ä</sCrIpT"), "ä<\\/sCrIpT");
    }

    #[test]
    fn media_files_get_a_neutral_extension() {
        assert_eq!(export_media_name("ab"), "ab.bin");
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn script_json_cannot_leave_or_confuse_the_script_element() {
        let v = json!({ "notes": "</script><script>alert(1)</script> <!--<script>" });
        let s = script_json(&v).expect("json");
        assert!(!s.contains('<'), "{s}");
        assert_eq!(serde_json::from_str::<Value>(&s).expect("parse"), v);
    }

    #[test]
    fn notes_are_packed_for_the_page() {
        let n = json!({
            "boundCase": "abc",
            "tags": [{ "id": 1, "name": "A", "color": "#f00" }],
            "links": [
                { "target": "r:k1", "tagId": 1 },
                { "target": "r:k2", "tagId": 2 },
                { "target": "r:k3", "tagId": 1 }
            ],
            "notes": [
                { "id": 7, "target": "r:k1", "text": "same", "author": "a", "createdAt": 5, "tagId": 1 },
                { "id": 8, "target": "r:k3", "text": "same", "author": "b", "createdAt": 6, "tagId": null }
            ],
            "bookmarks": []
        });
        let p = pack_notes(&n);
        assert_eq!(p["boundCase"], "abc");
        assert_eq!(p["tags"], n["tags"]);
        assert_eq!(p["links"], json!([]));
        assert_eq!(p["notes"], json!([]));
        assert_eq!(
            p["packed"]["linksByTag"],
            json!([[1, ["r:k1", "r:k3"]], [2, ["r:k2"]]])
        );
        assert_eq!(p["packed"]["texts"], json!(["same"]));
        assert_eq!(
            p["packed"]["notes"],
            json!([[7, "r:k1", 0, "a", 5, 1], [8, "r:k3", 0, "b", 6, null]])
        );
    }

    #[test]
    fn css_urls_without_asset_stay() {
        assert_eq!(
            inline_css_urls("a{background:url(/nope.png)}"),
            "a{background:url(/nope.png)}"
        );
    }
}
