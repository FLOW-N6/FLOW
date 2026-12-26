//! CASE/UCO JSON-LD (pinned: CASE 1.5.0 / UCO 1.5.0, see docs/decisions/0005-case-export.md).
//!
//! Structure of the `@graph`, one line per node, in this order:
//!
//! 1. `uco-tool:Tool` for flowN6 (engine version) and for the catalog (catalog version)
//! 2. per source file a `uco-observable:File` with `FileFacet` and `ContentDataFacet`
//!    (size, hashes SHA-256 and MD5 as `uco-types:Hash`)
//! 3. per artifact an object of the class from `maps_to.case` (mapped to a UCO class via
//!    `class_aliases`, otherwise `uco-observable:ObservableObject`) with the facets from
//!    `case/mapping.json`; `uco-core:description` carries `data` unchanged as JSON so that no
//!    field is lost (plus `time_raw`, the raw time values); `uco-core:tag` carries description,
//!    status, `record_key:<key>` and `deleted` for records recovered from an earlier state; plus a `uco-observable:ObservableRelationship` "Contained_Within" to the
//!    source file (with `source_ref`; `uco-core:Relationship` if the class is not an observable,
//!    e.g. `uco-location:Location`), referenced accounts/URLs (deduplicated; which identifiers
//!    denote the same account: `case/identity.rs`) and media
//!    (`uco-observable:ContentData`, "Attached_To" the artifact, "Contained_Within" the source file)
//! 4. per description file a `case-investigation:ProvenanceRecord` (version, SHA-256, status –
//!    `seed` means "not verified against real data" –, `verified_by`, `derived_from` as
//!    `uco-core:ExternalReference`) over all its artifacts
//! 5. one `case-investigation:InvestigativeAction` "flowN6 run" (tools as `instrument`, source
//!    files as `object`, provenance records as `result`)
//! 6. the `uco-core:Bundle` with all objects
//!
//! Only with `--annotations` ([`export_case_with`], off by default): after each annotated
//! artifact a `uco-core:Annotation` with the examiner's tags and comments from the sidecar
//! ([`annotations`]).
//!
//! IRIs are deterministic: `kb:<class>-<uuid>`; the UUID is derived from SHA-256 over the
//! identifying values (for artifacts: description_id, SHA-256 and path of the source file,
//! source_ref).

pub mod annotations;
mod identity;
pub mod light;
pub mod mapping;

use crate::source::{Artifact, CaseFile, DescriptionInfo, MediaLink, SourceFile};
use crate::time::{format_iso, parse_iso, unix_s_iso};
use crate::{ExportReport, ExportedFile, Format, Result, write_atomic};
use flown6_catalog::{Description, Status};
use identity::{Exhibits, Global, Scope, app_of};
use mapping::{Kind, Mapping, ObjectSpec, PropSpec, mapping, resolve_selector, shapes};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

pub const CASE_VERSION: &str = "1.5.0";
pub const UCO_VERSION: &str = "1.5.0";
/// Namespace of the knowledge base (`kb:`).
pub const KB_NAMESPACE: &str = "urn:flown6:kb:";
const TOOL_URL: &str = "https://github.com/FLOW-N6/FLOW";

/// The JSON-LD context of all exports.
pub fn context() -> Value {
    json!({
        "case-investigation": "https://ontology.caseontology.org/case/investigation/",
        "kb": KB_NAMESPACE,
        "uco-action": "https://ontology.unifiedcyberontology.org/uco/action/",
        "uco-core": "https://ontology.unifiedcyberontology.org/uco/core/",
        "uco-location": "https://ontology.unifiedcyberontology.org/uco/location/",
        "uco-observable": "https://ontology.unifiedcyberontology.org/uco/observable/",
        "uco-tool": "https://ontology.unifiedcyberontology.org/uco/tool/",
        "uco-types": "https://ontology.unifiedcyberontology.org/uco/types/",
        "xsd": "http://www.w3.org/2001/XMLSchema#"
    })
}

/// Exports the case file as CASE JSON-LD to `out` (without examiner annotations).
pub fn export_case(case: &Path, out: &Path) -> Result<ExportReport> {
    export_case_with(case, out, None)
}

/// [`export_case`]; with `annotations` (the sidecar of the case) the examiner's tags and comments
/// as `uco-core:Annotation` objects ([`annotations`]).
pub fn export_case_with(
    case: &Path,
    out: &Path,
    annotations: Option<&Path>,
) -> Result<ExportReport> {
    let cf = CaseFile::open(case)?;
    let ann = annotations
        .map(annotations::Annotations::load)
        .transpose()?;
    let mut stats = Stats::default();
    // The list of all node IRIs for the bundle goes into a temporary file next to the export.
    let spill = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    let sha256 = write_atomic(out, |w| {
        stats = write_case(&cf, w, Some(&spill), ann.as_ref())?;
        Ok(())
    })?;
    Ok(ExportReport {
        format: Format::Case,
        case_sha256: cf.case_sha256.clone(),
        manifest: None,
        out: out.to_path_buf(),
        artifacts: stats.artifacts,
        files: vec![ExportedFile {
            path: out.to_path_buf(),
            sha256,
            rows: stats.nodes,
        }],
        warnings: {
            let mut w = stats.warnings;
            w.extend(cf.problems());
            w
        },
        annotations: stats.annotations,
    })
}

/// Exports into memory and returns the JSON-LD document (for small case files, e.g. the fixture
/// run in `flowN6 validate`).
pub fn export_case_value(case: &Path) -> Result<(Value, Vec<String>)> {
    let cf = CaseFile::open(case)?;
    let mut buf: Vec<u8> = Vec::new();
    let stats = write_case(&cf, &mut buf, None, None)?;
    Ok((serde_json::from_slice(&buf)?, stats.warnings))
}

#[derive(Default)]
struct Stats {
    artifacts: u64,
    nodes: u64,
    warnings: Vec<String>,
    annotations: Option<annotations::AnnotationCount>,
}

/// Deterministic IRI: `kb:<kind>-<uuid>` with a UUID from SHA-256 (version nibble 5, RFC 4122
/// variant), so that UCO's recommendation "IRI ends in a UUID" is met.
pub fn iri(kind: &str, parts: &[&str]) -> String {
    render_iri(kind, &iri_uuid(kind, parts))
}

/// The 16 UUID bytes of [`iri`].
fn iri_uuid(kind: &str, parts: &[&str]) -> [u8; 16] {
    let mut h = Sha256::new();
    h.update(kind.as_bytes());
    for p in parts {
        h.update([0x1f]);
        h.update(p.as_bytes());
    }
    let d = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    b
}

fn render_iri(kind: &str, b: &[u8; 16]) -> String {
    let x = flown6_catalog::hex(b);
    format!(
        "kb:{kind}-{}-{}-{}-{}-{}",
        &x[..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..]
    )
}

/// Inverse of [`render_iri`]: kind and UUID bytes, `None` for any other form. Large exports keep
/// IRIs in this compact form (18 instead of ~100 bytes each, see [`IdSet`] and [`IdList`]).
fn parse_iri(id: &str) -> Option<(&str, [u8; 16])> {
    let rest = id.strip_prefix("kb:")?;
    let cut = rest.len().checked_sub(37)?;
    let (kind, tail) = (rest.get(..cut)?, rest.get(cut..)?.as_bytes());
    if tail[0] != b'-' {
        return None;
    }
    let mut out = [0u8; 16];
    let mut n = 0usize;
    let mut hi: Option<u8> = None;
    for (i, &c) in tail[1..].iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return None;
            }
            continue;
        }
        // Lowercase only: rendering must give back exactly the same text.
        let v = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => return None,
        };
        match hi.take() {
            None => hi = Some(v),
            Some(h) => {
                out[n] = (h << 4) | v;
                n += 1;
            }
        }
    }
    (n == 16).then_some((kind, out))
}

/// Set of IRIs for deduplication. IRIs from [`iri`] are kept as their UUID bytes: the UUID
/// already covers the kind (it is part of the hashed input).
#[derive(Default)]
struct IdSet {
    uuids: HashSet<[u8; 16]>,
    other: HashSet<String>,
}

impl IdSet {
    /// `true` if `id` was not in the set yet.
    fn insert(&mut self, id: &str) -> bool {
        match parse_iri(id) {
            Some((_, u)) => self.uuids.insert(u),
            None => self.other.insert(id.to_string()),
        }
    }
}

/// Append-only list of IRIs in a compact binary form, in a temporary file next to the export
/// (or in memory for [`export_case_value`]). The bundle lists every top-level node: for a case
/// with tens of millions of artifacts that list as `Vec<String>` (and then as a JSON array)
/// needed tens of GB of memory; here it costs 18 bytes per IRI on disk.
struct IdList {
    kinds: Vec<String>,
    kind_ix: HashMap<String, u16>,
    out: Spill,
}

enum Spill {
    Mem(Vec<u8>),
    File(std::io::BufWriter<std::fs::File>),
}

/// Kind index that marks a verbatim IRI (`u32` length, bytes).
const RAW_KIND: u16 = u16::MAX;

impl IdList {
    fn new(dir: Option<&Path>) -> Result<IdList> {
        let out = match dir {
            Some(d) => Spill::File(std::io::BufWriter::with_capacity(
                1 << 20,
                tempfile::tempfile_in(d)?,
            )),
            None => Spill::Mem(Vec::new()),
        };
        Ok(IdList {
            kinds: Vec::new(),
            kind_ix: HashMap::new(),
            out,
        })
    }

    fn push(&mut self, id: &str) -> Result<()> {
        let mut rec = Vec::with_capacity(18);
        match parse_iri(id) {
            Some((kind, u)) if self.kind_ix.contains_key(kind) || self.kinds.len() < 4096 => {
                let ix = match self.kind_ix.get(kind) {
                    Some(&ix) => ix,
                    None => {
                        let ix = self.kinds.len() as u16;
                        self.kinds.push(kind.to_string());
                        self.kind_ix.insert(kind.to_string(), ix);
                        ix
                    }
                };
                rec.extend_from_slice(&ix.to_le_bytes());
                rec.extend_from_slice(&u);
            }
            _ => {
                rec.extend_from_slice(&RAW_KIND.to_le_bytes());
                rec.extend_from_slice(&(id.len() as u32).to_le_bytes());
                rec.extend_from_slice(id.as_bytes());
            }
        }
        match &mut self.out {
            Spill::Mem(v) => v.extend_from_slice(&rec),
            Spill::File(f) => f.write_all(&rec)?,
        }
        Ok(())
    }

    /// Calls `f` for every IRI in the order of [`IdList::push`].
    fn for_each(self, mut f: impl FnMut(&str) -> Result<()>) -> Result<()> {
        use std::io::{Read, Seek};
        let mut r: Box<dyn Read> = match self.out {
            Spill::Mem(v) => Box::new(std::io::Cursor::new(v)),
            Spill::File(w) => {
                let mut file = w.into_inner().map_err(|e| e.into_error())?;
                file.rewind()?;
                Box::new(std::io::BufReader::with_capacity(1 << 20, file))
            }
        };
        let mut head = [0u8; 2];
        loop {
            match r.read_exact(&mut head) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let ix = u16::from_le_bytes(head);
            if ix == RAW_KIND {
                let mut len = [0u8; 4];
                r.read_exact(&mut len)?;
                let mut b = vec![0u8; u32::from_le_bytes(len) as usize];
                r.read_exact(&mut b)?;
                f(&String::from_utf8_lossy(&b))?;
            } else {
                let mut u = [0u8; 16];
                r.read_exact(&mut u)?;
                let kind = self.kinds.get(usize::from(ix)).map_or("", String::as_str);
                f(&render_iri(kind, &u))?;
            }
        }
    }
}

/// Placeholder for a list of references that is streamed into a node instead of being built
/// as a JSON array (see [`write_with_refs`]).
const REFS_SLOT: &str = "\u{1}flown6-refs\u{1}";

/// Writes `v` compactly; the string value [`REFS_SLOT`] becomes the array of references produced
/// by `refs`. Gives the same bytes as `serde_json::to_writer` with the array in place.
fn write_with_refs<W: Write + ?Sized>(
    w: &mut W,
    v: &Value,
    refs: impl FnOnce(&mut dyn FnMut(&str) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let text = serde_json::to_string(v)?;
    let slot = serde_json::to_string(REFS_SLOT)?;
    let Some((before, after)) = text.split_once(&slot) else {
        w.write_all(text.as_bytes())?;
        return Ok(());
    };
    w.write_all(before.as_bytes())?;
    w.write_all(b"[")?;
    let mut first = true;
    refs(&mut |id| {
        if !first {
            w.write_all(b",")?;
        }
        first = false;
        serde_json::to_writer(&mut *w, &reference(id))?;
        Ok(())
    })?;
    w.write_all(b"]")?;
    w.write_all(after.as_bytes())?;
    Ok(())
}

/// `uco-observable:URLHistoryEntry` → `urlhistoryentry`.
fn kind_of(class: &str) -> String {
    class
        .rsplit(':')
        .next()
        .unwrap_or(class)
        .to_ascii_lowercase()
}

fn typed(datatype: &str, value: impl Into<String>) -> Value {
    json!({ "@type": datatype, "@value": value.into() })
}

fn reference(id: &str) -> Value {
    json!({ "@id": id })
}

fn hash_node(parent: &str, method: &str, value: &str) -> Option<Value> {
    let v = value.trim();
    if v.is_empty() || !v.len().is_multiple_of(2) || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(json!({
        "@id": iri("hash", &[parent, method]),
        "@type": "uco-types:Hash",
        "uco-types:hashMethod": method,
        "uco-types:hashValue": typed("xsd:hexBinary", v.to_ascii_lowercase()),
    }))
}

struct Writer<'a, W: Write + ?Sized> {
    w: &'a mut W,
    first: bool,
    nodes: u64,
    /// All top-level nodes (for the bundle), in output order.
    top: IdList,
    /// Deduplicated objects already written (accounts, URLs, media).
    emitted: IdSet,
}

impl<W: Write + ?Sized> Writer<'_, W> {
    fn node(&mut self, v: &Value) -> Result<()> {
        self.node_with_refs(v, |_| Ok(()))
    }

    /// Like [`Writer::node`]; a [`REFS_SLOT`] in `v` is filled from `refs` (see
    /// [`write_with_refs`]).
    fn node_with_refs(
        &mut self,
        v: &Value,
        refs: impl FnOnce(&mut dyn FnMut(&str) -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        if let Some(id) = v.get("@id").and_then(Value::as_str) {
            self.top.push(id)?;
        }
        self.w.write_all(if self.first { b"\n" } else { b",\n" })?;
        self.first = false;
        write_with_refs(&mut *self.w, v, refs)?;
        self.nodes += 1;
        Ok(())
    }

    /// Writes a node only if its IRI has not occurred yet.
    fn node_once(&mut self, v: &Value) -> Result<()> {
        let id = v.get("@id").and_then(Value::as_str).unwrap_or_default();
        if self.emitted.insert(id) {
            self.node(v)
        } else {
            Ok(())
        }
    }
}

/// `spill`: folder for the temporary list of node IRIs (`None`: in memory).
///
/// Memory grows with the number of artifacts by about 40 bytes each (UUID set against duplicate
/// IRIs, artifact UUIDs per description for the provenance records) plus 24 bytes per source
/// file; the IRI list of the bundle and all node lists are streamed.
fn write_case<W: Write + ?Sized>(
    cf: &CaseFile,
    w: &mut W,
    spill: Option<&Path>,
    ann: Option<&annotations::Annotations>,
) -> Result<Stats> {
    let m = mapping()?;
    let sh = shapes()?;
    let mut stats = Stats::default();
    let engine_version = cf.meta("engine_version").unwrap_or("unknown").to_string();
    let catalog_commit = cf.meta("catalog_commit").unwrap_or("unknown").to_string();
    let created_at = cf.meta("created_at").and_then(parse_iso).map(format_iso);

    w.write_all(b"{\"@context\":")?;
    serde_json::to_writer(&mut *w, &context())?;
    w.write_all(b",\"@graph\":[")?;
    let mut out = Writer {
        w,
        first: true,
        nodes: 0,
        top: IdList::new(spill)?,
        emitted: IdSet::default(),
    };

    // 1. Tools
    let tool = iri("tool", &["flown6", &engine_version]);
    out.node(&json!({
        "@id": tool,
        "@type": "uco-tool:Tool",
        "uco-core:name": "flowN6",
        "uco-tool:toolType": "Extraction",
        "uco-tool:version": engine_version,
        "uco-tool:references": [typed("xsd:anyURI", TOOL_URL)],
    }))?;
    let catalog_tool = iri("tool", &["flown6-catalog", &catalog_commit]);
    let mut cat = json!({
        "@id": catalog_tool,
        "@type": "uco-tool:Tool",
        "uco-core:name": "flown6-catalog",
        "uco-tool:toolType": "Artifact catalog",
        "uco-tool:version": catalog_commit,
    });
    if let Some(h) = cf.meta("catalog_content_hash") {
        cat["uco-core:description"] = json!(format!("catalog_content_hash: {h}"));
    }
    out.node(&cat)?;

    // 2. Source files
    // Streamed; only the IRIs stay (relationships and the action's objects need them), as
    // (ID, UUID) in ID order: kind `file` is fixed.
    let exhibits = Exhibits::new(&cf.meta);
    let mut file_iris = FileIris::default();
    cf.for_each_source_file(|sf| {
        let identity = file_identity(sf, &exhibits);
        out.node(&file_node(sf, &identity))?;
        file_iris.push(sf, &identity);
        Ok(())
    })?;
    file_iris.seal();

    // 3. Artifacts
    let mut classes: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    for info in cf.descriptions.values() {
        let declared = info
            .parsed
            .as_ref()
            .and_then(|d| d.maps_to.as_ref())
            .and_then(|mt| mt.case.clone());
        let class = resolve_class(m, sh, declared.as_deref());
        if let Some(decl) = &declared
            && !sh.classes.contains_key(decl)
            && !m.class_aliases.contains_key(decl)
        {
            stats.warnings.push(format!("{}: maps_to.case `{decl}` is not a class in CASE {CASE_VERSION}; exported as {class}", info.id));
        }
        classes.insert(info.id.clone(), (class, declared));
    }
    // Artifact UUIDs per description (the kind is the same for all of them).
    let mut per_description: BTreeMap<String, (String, Vec<[u8; 16]>)> = BTreeMap::new();
    let mut ann_count = ann.map(|_| annotations::AnnotationCount::default());
    let mut artifact_iris: HashSet<[u8; 16]> = HashSet::new();
    let mut artifacts = 0u64;
    cf.for_each_artifact(None, |a| {
        artifacts += 1;
        let info = cf.descriptions.get(&a.description_id);
        let class = classes
            .get(&a.description_id)
            .map_or(m.fallback_class.as_str(), |(c, _)| c.as_str());
        let sf = cf.source_file(a.source_file_id);
        let sf = sf.as_ref();
        let kind = kind_of(class);
        // ObservableRelationship requires observables at both ends (not e.g. for uco-location:Location).
        let observable = sh.is_subclass(class, "uco-observable:Observable");
        let path = sf.map_or("", |s| s.path.as_str());
        let sha = sf.map(|s| file_identity(s, &exhibits)).unwrap_or_default();
        let sha = sha.as_ref();
        let mut uuid = iri_uuid(&kind, &[&a.description_id, sha, path, &a.source_ref]);
        if !artifact_iris.insert(uuid) {
            uuid = iri_uuid(
                &kind,
                &[
                    &a.description_id,
                    sha,
                    path,
                    &a.source_ref,
                    &a.id.to_string(),
                ],
            );
            artifact_iris.insert(uuid);
        }
        let id = render_iri(&kind, &uuid);
        let scope = Scope {
            app: app_of(&a.description_id),
            exhibit: exhibits.of(sf.map(|s| s.path.as_str())),
        };
        let (node, extra) = artifact_node(m, &id, class, &a, info, &scope);
        for e in extra {
            out.node_once(&e)?;
        }
        out.node(&node)?;
        if let (Some(ann), Some(count)) = (ann, ann_count.as_mut())
            && let Some(r) = ann.by_record.get(&a.record_key)
        {
            out.node(&annotation_node(&id, &a.record_key, r))?;
            count.annotations += 1;
            count.tag_assignments += r.tags.len() as u64;
            count.comments += r.comments.len() as u64;
        }
        let file = match (file_iris.get(a.source_file_id), sf) {
            // The row of the source file is lost: its placeholder.
            (None, Some(s)) if s.is_unknown() => {
                let node = file_node(s, &file_identity(s, &exhibits));
                out.node_once(&node)?;
                node["@id"].as_str().map(str::to_string)
            }
            (file, _) => file,
        };
        if let Some(file) = file {
            out.node(&relationship(
                &id,
                &file,
                "Contained_Within",
                Some(format!("source_ref: {}", a.source_ref)),
                observable,
            ))?;
        }
        for ml in &a.media {
            let (mid, mnode) = media_node(ml);
            if out.emitted.insert(&mid) {
                out.node(&mnode)?;
                if let Some(file) = ml.source_file_id.and_then(|i| file_iris.get(i)) {
                    let loc = match (ml.offset, ml.length) {
                        (Some(o), Some(l)) => Some(format!("offset: {o}, length: {l}")),
                        _ => None,
                    };
                    out.node(&relationship(&mid, &file, "Contained_Within", loc, true))?;
                }
            }
            out.node_once(&relationship(
                &mid,
                &id,
                "Attached_To",
                Some(format!("field: {}", ml.field)),
                observable,
            ))?;
        }
        match per_description.get_mut(&a.description_id) {
            Some((_, v)) => v.push(uuid),
            None => {
                per_description.insert(a.description_id.clone(), (kind, vec![uuid]));
            }
        }
        Ok(())
    })?;
    stats.artifacts = artifacts;
    if let (Some(ann), Some(mut count)) = (ann, ann_count) {
        count.not_exported =
            (ann.by_record.len() as u64).saturating_sub(count.annotations) + ann.other_targets;
        if count.not_exported > 0 {
            stats.warnings.push(format!(
                "{} annotated records or threads of the sidecar are not records of this case file; their tags and comments are not exported",
                count.not_exported
            ));
        }
        stats.annotations = Some(count);
    }

    // 4. Provenance per description file
    let mut provenance = Vec::new();
    for info in cf.descriptions.values() {
        let (class, declared) = classes
            .get(&info.id)
            .cloned()
            .unwrap_or_else(|| (m.fallback_class.clone(), None));
        let (kind, objs) = per_description
            .get(&info.id)
            .map_or(("", &[][..]), |(k, v)| (k.as_str(), v.as_slice()));
        let (pid, node) = provenance_node(info, &class, declared.as_deref(), !objs.is_empty());
        out.node_with_refs(&node, |f| {
            for u in objs {
                f(&render_iri(kind, u))?;
            }
            Ok(())
        })?;
        provenance.push(pid);
    }

    // 5. Investigative Action
    let mut action = json!({
        "@id": iri("investigativeaction", &[&engine_version, &catalog_commit, cf.meta("image_hash").unwrap_or(""), cf.meta("created_at").unwrap_or("")]),
        "@type": "case-investigation:InvestigativeAction",
        "uco-core:name": "flowN6 run",
        "uco-action:instrument": [reference(&tool), reference(&catalog_tool)],
    });
    let mut desc = Vec::new();
    for k in ["image_kind", "image_hash"] {
        if let Some(v) = cf.meta(k).filter(|v| !v.is_empty()) {
            desc.push(json!(format!("{k}: {v}")));
        }
    }
    if !desc.is_empty() {
        action["uco-core:description"] = Value::Array(desc);
    }
    if !file_iris.is_empty() {
        action["uco-action:object"] = json!(REFS_SLOT);
    }
    if !provenance.is_empty() {
        action["uco-action:result"] =
            Value::Array(provenance.iter().map(|i| reference(i)).collect());
    }
    if let Some(t) = &created_at {
        action["uco-action:endTime"] = typed("xsd:dateTime", t.clone());
    }
    out.node_with_refs(&action, |f| {
        for (_, u) in &file_iris.ids {
            f(&render_iri("file", u))?;
        }
        Ok(())
    })?;

    // 6. Bundle
    let mut bundle = json!({
        "@id": iri("bundle", &[&engine_version, &catalog_commit, cf.meta("image_hash").unwrap_or(""), cf.meta("created_at").unwrap_or(""), &artifacts.to_string()]),
        "@type": "uco-core:Bundle",
        "uco-core:name": "flowN6 CASE export",
        "uco-core:specVersion": format!("CASE {CASE_VERSION}"),
        "uco-core:description": [
            format!("engine_version: {engine_version}"),
            format!("catalog_commit: {catalog_commit}"),
            format!("case_schema_version: {}", cf.meta("schema_version").unwrap_or("")),
            format!("case_file_sha256: {}", cf.case_sha256),
            format!("UCO {UCO_VERSION}"),
        ],
    });
    if let Some(t) = &created_at {
        bundle["uco-core:objectCreatedTime"] = typed("xsd:dateTime", t.clone());
    }
    bundle["uco-core:object"] = json!(REFS_SLOT);
    // The bundle lists all nodes written before it (not itself).
    let top = std::mem::replace(&mut out.top, IdList::new(None)?);
    out.node_with_refs(&bundle, |f| top.for_each(f))?;
    stats.nodes = out.nodes;
    out.w.write_all(b"\n]}\n")?;
    Ok(stats)
}

/// `uco-core:Annotation` with the examiner's tags and comments on the artifact `artifact`.
fn annotation_node(artifact: &str, record_key: &str, r: &annotations::RecordAnnotation) -> Value {
    let mut node = json!({
        "@id": iri("annotation", &[record_key]),
        "@type": "uco-core:Annotation",
        "uco-core:name": "Examiner annotation",
        "uco-core:object": [reference(artifact)],
    });
    if !r.tags.is_empty() {
        node["uco-core:tag"] = json!(r.tags);
    }
    let st = annotations::statements(r);
    if !st.is_empty() {
        node["uco-core:statement"] = json!(st);
    }
    if let Some(ms) = r.first_ms {
        node["uco-core:objectCreatedTime"] =
            typed("xsd:dateTime", format_iso(ms.saturating_mul(1_000_000)));
    }
    node
}

/// IRIs of the source files (kind `file`, see [`file_node`]) as (ID, UUID), ascending by ID.
#[derive(Default)]
struct FileIris {
    ids: Vec<(i64, [u8; 16])>,
}

impl FileIris {
    fn push(&mut self, sf: &SourceFile, identity: &str) {
        self.ids
            .push((sf.id, iri_uuid("file", &[identity, &sf.path])));
    }

    /// Source files arrive in ID order; sorting is a safeguard for the binary search.
    fn seal(&mut self) {
        if !self.ids.is_sorted_by_key(|x| x.0) {
            self.ids.sort_by_key(|x| x.0);
        }
    }

    fn get(&self, sf_id: i64) -> Option<String> {
        let i = self.ids.binary_search_by_key(&sf_id, |x| x.0).ok()?;
        Some(render_iri("file", &self.ids[i].1))
    }

    fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

fn resolve_class(m: &Mapping, sh: &mapping::ShapesLight, declared: Option<&str>) -> String {
    let Some(c) = declared else {
        return m.fallback_class.clone();
    };
    let c = m.class_aliases.get(c).map_or(c, String::as_str);
    if sh.classes.contains_key(c) && sh.is_subclass(c, "uco-core:UcoObject") {
        c.to_string()
    } else {
        m.fallback_class.clone()
    }
}

/// What identifies a source file besides its path: its hash. The placeholder of a lost one
/// (ADR 0065) has none, and the same placeholder path stands for different files in different
/// case files: there the exhibit.
fn file_identity<'a>(sf: &'a SourceFile, exhibits: &Exhibits) -> Cow<'a, str> {
    if sf.is_unknown() {
        format!("unknown\u{1f}{}", exhibits.of(Some(&sf.path)).key).into()
    } else {
        sf.sha256.as_str().into()
    }
}

fn file_node(sf: &SourceFile, identity: &str) -> Value {
    let id = iri("file", &[identity, &sf.path]);
    if sf.is_unknown() {
        // No facet: name, path, size and hashes are not known.
        return json!({
            "@id": id,
            "@type": "uco-observable:File",
            "uco-core:description": format!(
                "Source file unknown: its entry was lost through damage to the case file. Placeholder: {}",
                sf.path
            ),
        });
    }
    let name = sf.path.rsplit('/').next().unwrap_or(&sf.path);
    let mut ff = Map::new();
    ff.insert("@id".into(), json!(iri("filefacet", &[&id])));
    ff.insert("@type".into(), json!("uco-observable:FileFacet"));
    ff.insert("uco-observable:fileName".into(), json!(name));
    ff.insert("uco-observable:filePath".into(), json!(sf.path));
    if let Some((_, ext)) = name
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
    {
        ff.insert("uco-observable:extension".into(), json!(ext));
    }
    ff.insert(
        "uco-observable:sizeInBytes".into(),
        typed("xsd:integer", sf.size.to_string()),
    );
    for (prop, v) in [
        ("uco-observable:modifiedTime", sf.mtime),
        ("uco-observable:accessedTime", sf.atime),
        ("uco-observable:metadataChangeTime", sf.ctime),
        ("uco-observable:observableCreatedTime", sf.btime),
    ] {
        if let Some(t) = v.and_then(unix_s_iso) {
            ff.insert(prop.into(), typed("xsd:dateTime", t));
        }
    }
    let mut cd = Map::new();
    cd.insert("@id".into(), json!(iri("contentdatafacet", &[&id])));
    cd.insert("@type".into(), json!("uco-observable:ContentDataFacet"));
    cd.insert(
        "uco-observable:sizeInBytes".into(),
        typed("xsd:integer", sf.size.to_string()),
    );
    let hashes: Vec<Value> = [
        ("SHA256", sf.sha256.as_str()),
        ("MD5", sf.md5.as_str()),
        ("SHA1", sf.sha1.as_deref().unwrap_or("")),
    ]
    .iter()
    .filter_map(|(m, v)| hash_node(&id, m, v))
    .collect();
    if !hashes.is_empty() {
        cd.insert("uco-observable:hash".into(), Value::Array(hashes));
    }
    let mut node = json!({
        "@id": id,
        "@type": "uco-observable:File",
        "uco-core:hasFacet": [Value::Object(ff), Value::Object(cd)],
    });
    if let Some(inode) = &sf.inode {
        node["uco-core:description"] = json!(format!("inode: {inode}"));
    }
    node
}

fn media_node(ml: &MediaLink) -> (String, Value) {
    let id = iri("contentdata", &[&ml.sha256]);
    let mut cd = Map::new();
    cd.insert("@id".into(), json!(iri("contentdatafacet", &[&id])));
    cd.insert("@type".into(), json!("uco-observable:ContentDataFacet"));
    cd.insert(
        "uco-observable:sizeInBytes".into(),
        typed("xsd:integer", ml.size.to_string()),
    );
    if let Some(mime) = &ml.mime {
        cd.insert("uco-observable:mimeType".into(), json!(mime));
    }
    let hashes: Vec<Value> = [
        ("SHA256", ml.sha256.as_str()),
        ("MD5", ml.md5.as_str()),
        ("SHA1", ml.sha1.as_deref().unwrap_or("")),
    ]
    .iter()
    .filter_map(|(m, v)| hash_node(&id, m, v))
    .collect();
    if !hashes.is_empty() {
        cd.insert("uco-observable:hash".into(), Value::Array(hashes));
    }
    let node = json!({
        "@id": id,
        "@type": "uco-observable:ContentData",
        "uco-core:description": format!("media_store_path: {}", ml.store_path()),
        "uco-core:hasFacet": [Value::Object(cd)],
    });
    (id, node)
}

fn relationship(
    source: &str,
    target: &str,
    kind: &str,
    description: Option<String>,
    observable: bool,
) -> Value {
    let mut r = json!({
        "@id": iri("relationship", &[source, target, kind, description.as_deref().unwrap_or("")]),
        "@type": if observable { "uco-observable:ObservableRelationship" } else { "uco-core:Relationship" },
        "uco-core:source": [reference(source)],
        "uco-core:target": reference(target),
        "uco-core:kindOfRelationship": kind,
        "uco-core:isDirectional": true,
    });
    if let Some(d) = description {
        r["uco-core:description"] = json!(d);
    }
    r
}

fn status_text(s: Status) -> &'static str {
    match s {
        Status::Seed => "status: seed – not verified against real data",
        Status::Tested => "status: tested – checked against a test device with ground truth",
        Status::Verified => {
            "status: verified – confirmed by at least one third-party verification package"
        }
        Status::Draft => "status: draft – without confirmed ground truth",
    }
}

fn provenance_node(
    info: &DescriptionInfo,
    class: &str,
    declared: Option<&str>,
    has_objects: bool,
) -> (String, Value) {
    let id = iri("provenancerecord", &[&info.id, &info.sha256]);
    let mut desc = vec![
        json!(format!("description_id: {}", info.id)),
        json!(format!("description_version: {}", info.version)),
        json!(format!("description_sha256: {}", info.sha256)),
    ];
    let mut tags = vec![json!(format!("description:{}", info.id))];
    let mut refs = Vec::new();
    match &info.parsed {
        Some(d) => {
            let st = d.status();
            desc.push(json!(status_text(st)));
            tags.push(json!(format!("status:{}", st.as_str())));
            if st == Status::Seed {
                tags.push(json!("not verified against real data"));
            }
            for v in &d.verified_by {
                let mut s = format!(
                    "verified_by: by={}; package={}; date={}",
                    v.by, v.package, v.date
                );
                if let Some(av) = &v.app_version {
                    s.push_str(&format!("; app_version={av}"));
                }
                desc.push(json!(s));
            }
            for (i, df) in d.derived_from.iter().enumerate() {
                let mut r = json!({
                    "@id": iri("externalreference", &[&id, &i.to_string()]),
                    "@type": "uco-core:ExternalReference",
                    "uco-core:definingContext": format!("derived_from: project={}; license={}; what={}", df.project, df.license, df.what),
                    "uco-core:referenceURL": typed("xsd:anyURI", df.url.clone()),
                });
                let ident: Vec<String> = [
                    df.path.as_ref().map(|p| format!("path={p}")),
                    df.commit.as_ref().map(|c| format!("commit={c}")),
                ]
                .into_iter()
                .flatten()
                .collect();
                if !ident.is_empty() {
                    r["uco-core:externalIdentifier"] = json!(ident.join("; "));
                }
                refs.push(r);
            }
        }
        None => desc.push(json!(
            "status: unknown – embedded description file does not parse"
        )),
    }
    match declared {
        Some(dc) if dc != class => {
            desc.push(json!(format!("maps_to.case: {dc} (exported as {class})")))
        }
        Some(dc) => desc.push(json!(format!("maps_to.case: {dc}"))),
        None => desc.push(json!(format!("maps_to.case: – (exported as {class})"))),
    }
    let mut node = json!({
        "@id": id,
        "@type": "case-investigation:ProvenanceRecord",
        "uco-core:name": info.id,
        "uco-core:description": desc,
        "uco-core:tag": tags,
    });
    if !refs.is_empty() {
        node["uco-core:externalReference"] = Value::Array(refs);
    }
    if has_objects {
        // Filled while writing (can be millions of references).
        node["uco-core:object"] = json!(REFS_SLOT);
    }
    (id, node)
}

/// Builds the artifact node; also returns referenced, deduplicated objects.
fn artifact_node(
    m: &Mapping,
    id: &str,
    class: &str,
    a: &Artifact,
    info: Option<&DescriptionInfo>,
    scope: &Scope,
) -> (Value, Vec<Value>) {
    let data = a.data_json();
    let mut extra = Vec::new();
    let mut facets = Vec::new();
    if let (Some(spec), Some(d)) = (m.classes.get(class), info.and_then(|i| i.parsed.as_ref())) {
        for f in &spec.facets {
            let fid = iri(&kind_of(&f.ty), &[id]);
            if let Some(props) = fill(m, &fid, &f.properties, d, &data, scope, &mut extra) {
                let mut node = Map::new();
                node.insert("@id".into(), json!(fid));
                node.insert("@type".into(), json!(f.ty));
                node.extend(props);
                facets.push(Value::Object(node));
            }
        }
    }
    let mut node = Map::new();
    node.insert("@id".into(), json!(id));
    match m.extra_types.get(class) {
        Some(extra) if !extra.is_empty() => {
            let mut ts = vec![json!(class)];
            ts.extend(extra.iter().map(|t| json!(t)));
            node.insert("@type".into(), Value::Array(ts));
        }
        _ => {
            node.insert("@type".into(), json!(class));
        }
    }
    let mut desc = vec![json!(format!("data: {}", a.data))];
    if let Some(t) = &a.time_raw {
        // Raw values of the datetime fields before conversion to UTC.
        desc.push(json!(format!("time_raw: {t}")));
    }
    if let Some(e) = &a.error {
        desc.push(json!(format!("error: {e}")));
    }
    node.insert("uco-core:description".into(), Value::Array(desc));
    let mut tags = vec![json!(format!("description:{}", a.description_id))];
    if let Some(i) = info {
        tags.push(json!(format!("status:{}", i.status())));
    }
    if !a.record_key.is_empty() {
        tags.push(json!(format!("record_key:{}", a.record_key)));
    }
    // Recovered from an earlier state of the source (Q3 of the canonical data layer).
    if flown6_case::is_deleted(&a.source_ref) {
        tags.push(json!("deleted"));
    }
    node.insert("uco-core:tag".into(), Value::Array(tags));
    if !facets.is_empty() {
        node.insert("uco-core:hasFacet".into(), Value::Array(facets));
    }
    (Value::Object(node), extra)
}

/// Fills the properties of a facet or embedded node; `None` if none applies.
fn fill(
    m: &Mapping,
    parent: &str,
    specs: &[PropSpec],
    d: &Description,
    data: &Map<String, Value>,
    scope: &Scope,
    extra: &mut Vec<Value>,
) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for p in specs {
        if out.contains_key(&p.property) {
            continue;
        }
        if p.kind == Kind::Inline {
            let Some(ty) = p.ty.as_deref() else { continue };
            let nid = iri(&kind_of(ty), &[parent, &p.property]);
            if let Some(props) = fill(m, &nid, &p.properties, d, data, scope, extra) {
                let mut node = Map::new();
                node.insert("@id".into(), json!(nid));
                node.insert("@type".into(), json!(ty));
                node.extend(props);
                out.insert(p.property.clone(), Value::Object(node));
            }
            continue;
        }
        for sel in &p.from {
            let Some(field) = resolve_selector(sel, d) else {
                continue;
            };
            let Some(raw) = data.get(field).filter(|v| !v.is_null()) else {
                continue;
            };
            let value = if p.kind == Kind::Object {
                object_refs(m, p, raw, scope, extra)
            } else if let (true, Value::Array(items)) = (p.multi, raw) {
                let vs: Vec<Value> = items.iter().filter_map(|v| literal(p.kind, v)).collect();
                (!vs.is_empty()).then_some(Value::Array(vs))
            } else {
                literal(p.kind, raw)
            };
            if let Some(v) = value {
                out.insert(p.property.clone(), v);
                break;
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn object_refs(
    m: &Mapping,
    p: &PropSpec,
    raw: &Value,
    scope: &Scope,
    extra: &mut Vec<Value>,
) -> Option<Value> {
    let spec = m.objects.get(p.object.as_deref()?)?;
    let values: Vec<String> = match raw {
        Value::Array(items) if p.multi => items.iter().filter_map(scalar_text).collect(),
        Value::Array(_) => return None,
        Value::String(s) if p.multi && spec.account && !s.trim().is_empty() => {
            identity::split_list(s)
        }
        other => scalar_text(other).into_iter().collect(),
    };
    // Different spellings of one phone number or address are one reference.
    let mut seen = BTreeSet::new();
    let mut refs = Vec::new();
    for v in values.into_iter().collect::<BTreeSet<_>>() {
        let (id, node) = if spec.account {
            account_node(m, spec, v, scope)
        } else {
            let id = iri(&kind_of(&spec.class), &[&spec.class, &v]);
            let node = object_node(spec, &id, v);
            (id, node)
        };
        if seen.insert(id.clone()) {
            extra.push(node);
            refs.push(reference(&id));
        }
    }
    match refs.len() {
        0 => None,
        1 if !p.multi => refs.pop(),
        _ => Some(Value::Array(refs)),
    }
}

/// Account for the identifier `value` ([`identity`]): a phone number or an e-mail address is one
/// node for the whole export, whatever kind of record names it; any other identifier one node per
/// app and exhibit, which its description names.
fn account_node(m: &Mapping, spec: &ObjectSpec, value: String, scope: &Scope) -> (String, Value) {
    let (spec, value) = match identity::global(&value) {
        Some(Global::Phone(v)) => (m.objects.get("phone_account").unwrap_or(spec), v),
        Some(Global::Email(v)) => (m.objects.get("account").unwrap_or(spec), v),
        None => {
            let id = iri(
                &kind_of(&spec.class),
                &[&spec.class, &value, "scope", &scope.app, &scope.exhibit.key],
            );
            let mut text = format!("identifier valid only within: app={}", scope.app);
            if !scope.exhibit.label.is_empty() {
                text.push_str(&format!("; exhibit={}", scope.exhibit.label));
            }
            let mut node = object_node(spec, &id, value);
            node["uco-core:description"] = json!(text);
            return (id, node);
        }
    };
    let id = iri(&kind_of(&spec.class), &[&spec.class, &value]);
    let node = object_node(spec, &id, value);
    (id, node)
}

fn object_node(spec: &ObjectSpec, id: &str, value: String) -> Value {
    json!({
        "@id": id,
        "@type": spec.class,
        "uco-core:hasFacet": [{
            "@id": iri(&kind_of(&spec.facet), &[id]),
            "@type": spec.facet,
            spec.property.clone(): value,
        }],
    })
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Integer from a `data` value: number (also integral f64) or number as text.
/// Shared rule for the CASE and Parquet export.
pub(crate) fn coerce_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.fract() == 0.0 && f.abs() < 9.0e15)
                .map(|f| f as i64)
        }),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Boolean from a `data` value: bool, 0/1 or "true"/"false"/"1"/"0".
/// Shared rule for the CASE and Parquet export.
pub(crate) fn coerce_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_i64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        Value::String(s) => match s.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Converts a JSON value from `data` into a JSON-LD literal of the requested kind.
fn literal(kind: Kind, v: &Value) -> Option<Value> {
    match kind {
        Kind::String => match v {
            Value::String(s) if !s.is_empty() => Some(json!(s)),
            Value::Number(n) => Some(json!(n.to_string())),
            Value::Bool(b) => Some(json!(b.to_string())),
            _ => None,
        },
        Kind::Integer => {
            let i = coerce_i64(v)?;
            Some(typed("xsd:integer", i.to_string()))
        }
        Kind::Decimal => {
            let f = match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            }
            .filter(|f| f.is_finite())?;
            // Display of f64 never writes exponents; that is a valid xsd:decimal.
            Some(typed("xsd:decimal", format!("{f}")))
        }
        Kind::Boolean => {
            let b = coerce_bool(v)?;
            Some(json!(b))
        }
        Kind::Datetime => v
            .as_str()
            .and_then(parse_iso)
            .map(|ns| typed("xsd:dateTime", format_iso(ns))),
        Kind::AnyUri => match v {
            Value::String(s)
                if !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control()) =>
            {
                Some(typed("xsd:anyURI", s.clone()))
            }
            _ => None,
        },
        Kind::Object | Kind::Inline => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coercion_rules() {
        assert_eq!(coerce_i64(&json!(3)), Some(3));
        assert_eq!(coerce_i64(&json!(3.0)), Some(3));
        assert_eq!(coerce_i64(&json!(3.5)), None);
        assert_eq!(coerce_i64(&json!(" 42 ")), Some(42));
        assert_eq!(coerce_i64(&json!("x")), None);
        assert_eq!(coerce_bool(&json!(true)), Some(true));
        assert_eq!(coerce_bool(&json!(0)), Some(false));
        assert_eq!(coerce_bool(&json!("1")), Some(true));
        assert_eq!(coerce_bool(&json!(2)), None);
    }

    #[test]
    fn iris_are_deterministic_uuids() {
        let a = iri("message", &["x", "y"]);
        assert_eq!(a, iri("message", &["x", "y"]));
        assert_ne!(a, iri("message", &["xy"]));
        let uuid = a.strip_prefix("kb:message-").expect("prefix");
        assert_eq!(uuid.len(), 36);
        assert_eq!(&uuid[14..15], "5");
        assert!(matches!(&uuid[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn compact_iris_round_trip() {
        let a = iri("urlhistoryentry", &["x"]);
        let (kind, u) = parse_iri(&a).expect("parse");
        assert_eq!(kind, "urlhistoryentry");
        assert_eq!(render_iri(kind, &u), a);
        // Anything not rendered by `iri` stays verbatim.
        for other in [
            "kb:x",
            "urn:foo",
            &a.to_uppercase(),
            &a.replace("kb:", "kb:-")[..],
        ] {
            if let Some((k, u)) = parse_iri(other) {
                assert_eq!(render_iri(k, &u), other);
            }
        }
        assert!(parse_iri(&a.to_ascii_uppercase()).is_none());

        let mut set = IdSet::default();
        assert!(set.insert(&a));
        assert!(!set.insert(&a));
        assert!(set.insert("urn:not-a-uuid"));
        assert!(!set.insert("urn:not-a-uuid"));

        let dir = tempfile::tempdir().expect("dir");
        for spill in [None, Some(dir.path())] {
            let ids = vec![
                a.clone(),
                "urn:raw".to_string(),
                iri("file", &["y"]),
                a.clone(),
            ];
            let mut l = IdList::new(spill).expect("list");
            for i in &ids {
                l.push(i).expect("push");
            }
            let mut back = vec![];
            l.for_each(|i| {
                back.push(i.to_string());
                Ok(())
            })
            .expect("read");
            assert_eq!(back, ids);
        }
    }

    /// Streaming a reference list gives the same bytes as serialising the whole array.
    #[test]
    fn spliced_reference_lists_match_serde() {
        let ids = ["kb:a-1", "kb:\"quoted\"", "kb:c"];
        let mut whole = json!({ "@id": "kb:x", "uco-core:object": [], "z": 1 });
        whole["uco-core:object"] = Value::Array(ids.iter().map(|i| reference(i)).collect());
        let mut slot = whole.clone();
        slot["uco-core:object"] = json!(REFS_SLOT);
        let mut out = Vec::new();
        write_with_refs(&mut out, &slot, |f| {
            for i in ids {
                f(i)?;
            }
            Ok(())
        })
        .expect("write");
        assert_eq!(out, serde_json::to_vec(&whole).expect("json"));
        slot["uco-core:object"] = json!(REFS_SLOT);
        let mut empty = Vec::new();
        write_with_refs(&mut empty, &slot, |_| Ok(())).expect("write");
        whole["uco-core:object"] = json!([]);
        assert_eq!(empty, serde_json::to_vec(&whole).expect("json"));
    }

    #[test]
    fn literals() {
        assert_eq!(
            literal(Kind::Integer, &json!(12.0)),
            Some(typed("xsd:integer", "12"))
        );
        assert_eq!(literal(Kind::Integer, &json!(12.5)), None);
        assert_eq!(
            literal(Kind::Decimal, &json!(0.0000001)),
            Some(typed("xsd:decimal", "0.0000001"))
        );
        assert_eq!(
            literal(Kind::Datetime, &json!("2026-10-20T14:03:12Z")),
            Some(typed("xsd:dateTime", "2026-10-20T14:03:12Z"))
        );
        assert_eq!(literal(Kind::Datetime, &json!("gestern")), None);
        assert_eq!(literal(Kind::Boolean, &json!(1)), Some(json!(true)));
        assert_eq!(literal(Kind::String, &json!("")), None);
        assert_eq!(literal(Kind::AnyUri, &json!("a b")), None);
    }
}
