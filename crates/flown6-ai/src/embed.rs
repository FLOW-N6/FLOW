//! Embeddings of a case (ADR 0080): texts of the records and images become vectors in
//! `case.vectors`, made by a service with the OpenAI embeddings interface (e.g. vLLM with a
//! multimodal embedding model). The case file and the sidecar are only read.
//!
//! Two ways to ask, tried in this order:
//! - `messages`: one item per request with the instruction as system message, the form
//!   multimodal embedding models are trained with (and the only one that takes images);
//! - `input`: a list of texts per request, for services that know nothing else.
//!
//! The way that worked is written into the file: a query must be asked the same way as what
//! it is compared with.

use crate::enrich::Progress;
use crate::remote::{Transport, service_error};
use crate::settings::AiSettings;
use crate::{AiError, Result};
use base64::Engine as _;
use bytes::Bytes;
use flown6_case::vectors::{Kind, Model, VectorStore, default_vectors, quantise};
use serde::Serialize;
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(300);
/// Longest wait for the first answer of the service ([`Embedder::probe`]). Long enough for a
/// service that loads its model on the first request, short enough that a service which accepts
/// the connection and never answers does not keep a run waiting for minutes.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
/// Texts per request in the `input` form.
const BATCH: usize = 32;
/// Longest text that is embedded (characters); the rest of a record is left out.
const MAX_TEXT: usize = 2000;
/// A run ends after this many rounds in a row in which nothing worked.
const MAX_FAILED_ROUNDS: u32 = 5;
const DEFAULT_PARALLEL: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Messages,
    Input,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Format::Messages => "messages",
            Format::Input => "input",
        }
    }
}

/// What is sent to be embedded.
pub enum Item<'a> {
    Text(&'a str),
    /// A JPEG (the thumbnail of a media file).
    Jpeg(&'a [u8]),
}

pub struct Embedder<'c> {
    transport: Transport,
    /// Set: requests in flight give up ([`AiError::Cancelled`]) instead of waiting for the
    /// service.
    cancel: Option<&'c AtomicBool>,
    model: String,
    /// 0 = as the model gives them.
    dimensions: usize,
    instruction: String,
    query_instruction: String,
    parallel: usize,
    format: Format,
}

impl<'c> Embedder<'c> {
    /// From the settings. `format`: how the vectors of a file were asked for (queries), or
    /// `None` to find out with [`Embedder::probe`].
    pub fn new(s: &AiSettings, format: Option<Format>) -> Result<Embedder<'c>> {
        let e = &s.embeddings;
        if !s.embeddings_active() {
            return Err(AiError::Input(
                "Embeddings are switched off in the AI settings".into(),
            ));
        }
        let ep = flown6_net::llm::Endpoint::parse(&e.endpoint.base_url)
            .map_err(|e| AiError::Input(e.to_string()))?;
        // An address without a path means the usual `/v1`.
        let base = if ep.base_path.trim_matches('/').is_empty() {
            format!("{}/v1", e.endpoint.base_url.trim().trim_end_matches('/'))
        } else {
            e.endpoint.base_url.trim().to_string()
        };
        Ok(Embedder {
            transport: Transport::endpoint(&base, e.endpoint.api_key.clone())?,
            cancel: None,
            model: e.endpoint.model.trim().to_string(),
            dimensions: e.dimensions as usize,
            instruction: e.instruction.clone(),
            query_instruction: e.query_instruction.clone(),
            parallel: e.endpoint.parallel.unwrap_or(DEFAULT_PARALLEL).clamp(1, 64) as usize,
            format: format.unwrap_or(Format::Messages),
        })
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    fn messages_body(&self, instruction: &str, item: &Item<'_>) -> J {
        let content = match item {
            Item::Text(t) => json!([{ "type": "text", "text": t }]),
            Item::Jpeg(b) => json!([{
                "type": "image_url",
                "image_url": { "url": format!(
                    "data:image/jpeg;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(b)
                ) },
            }]),
        };
        json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": [{ "type": "text", "text": instruction }] },
                { "role": "user", "content": content },
            ],
            "encoding_format": "float",
            "add_generation_prompt": true,
        })
    }

    fn post(
        &self,
        rt: &tokio::runtime::Runtime,
        body: &J,
        timeout: Duration,
    ) -> Result<Vec<Vec<f32>>> {
        let body = Bytes::from(body.to_string());
        let (status, v) = match self.cancel {
            Some(cancel) => self.transport.post_cancellable(
                rt,
                "embeddings",
                "application/json",
                body,
                timeout,
                cancel,
            )?,
            None => self
                .transport
                .post(rt, "embeddings", "application/json", body, timeout)?,
        };
        if !(200..300).contains(&status) {
            return Err(service_error(status, &v));
        }
        let data = v["data"]
            .as_array()
            .ok_or_else(|| AiError::Service("the service answered without `data`".into()))?;
        let mut out: Vec<(u64, Vec<f32>)> = Vec::with_capacity(data.len());
        for (i, d) in data.iter().enumerate() {
            let vec: Vec<f32> = d["embedding"]
                .as_array()
                .ok_or_else(|| AiError::Service("the service answered without a vector".into()))?
                .iter()
                .map(|x| x.as_f64().unwrap_or(f64::NAN) as f32)
                .collect();
            out.push((d["index"].as_u64().unwrap_or(i as u64), vec));
        }
        out.sort_by_key(|(i, _)| *i);
        Ok(out.into_iter().map(|(_, v)| v).collect())
    }

    /// Shortens to the wanted length (models with Matryoshka training keep their meaning in
    /// the leading dimensions) and quantises.
    fn store_form(&self, v: &[f32]) -> Result<Vec<u8>> {
        let n = if self.dimensions == 0 {
            v.len()
        } else {
            self.dimensions.min(v.len())
        };
        quantise(&v[..n]).ok_or_else(|| AiError::Service("the service gave an empty vector".into()))
    }

    fn one(
        &self,
        rt: &tokio::runtime::Runtime,
        instruction: &str,
        item: &Item<'_>,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        let body = match (self.format, item) {
            (Format::Messages, _) => self.messages_body(instruction, item),
            (Format::Input, Item::Text(t)) => {
                json!({ "model": self.model, "input": [t], "encoding_format": "float" })
            }
            (Format::Input, Item::Jpeg(_)) => {
                return Err(AiError::Service(
                    "this service takes texts only (no `messages` form)".into(),
                ));
            }
        };
        let v = self.post(rt, &body, timeout)?;
        self.store_form(
            v.first()
                .ok_or_else(|| AiError::Service("the service gave no vector".into()))?,
        )
    }

    /// Finds out how the service wants to be asked and how long its vectors are (after
    /// shortening). An error means the service cannot be used at all.
    pub fn probe(&mut self, rt: &tokio::runtime::Runtime) -> Result<usize> {
        self.format = Format::Messages;
        let flow = Item::Text("FLOW");
        match self.one(rt, &self.instruction, &flow, PROBE_TIMEOUT) {
            Ok(v) => Ok(v.len()),
            // Not reachable (or no answer in time) is not a matter of form.
            Err(e @ (AiError::Net(_) | AiError::Io(_) | AiError::Cancelled)) => Err(e),
            Err(_) => {
                self.format = Format::Input;
                Ok(self.one(rt, &self.instruction, &flow, PROBE_TIMEOUT)?.len())
            }
        }
    }

    /// Vector of a search query, in the form the stored vectors have.
    pub fn query(&self, rt: &tokio::runtime::Runtime, text: &str) -> Result<Vec<u8>> {
        self.one(rt, &self.query_instruction, &Item::Text(text), TIMEOUT)
    }

    /// Embeds what is to be stored; one result per item, in order.
    fn documents(&self, items: &[Item<'_>]) -> Vec<Result<Vec<u8>>> {
        let all_text = items.iter().all(|i| matches!(i, Item::Text(_)));
        let chunk = if self.format == Format::Input && all_text {
            BATCH
        } else {
            1
        };
        let jobs: Vec<&[Item<'_>]> = items.chunks(chunk).collect();
        let per_worker = jobs.len().div_ceil(self.parallel).max(1);
        let mut out: Vec<Result<Vec<u8>>> = Vec::with_capacity(items.len());
        std::thread::scope(|scope| {
            let handles: Vec<_> = jobs
                .chunks(per_worker)
                .map(|mine| {
                    let count: usize = mine.iter().map(|j| j.len()).sum();
                    let h = scope.spawn(move || {
                        let mut res: Vec<Result<Vec<u8>>> = Vec::new();
                        let rt = match crate::runtime() {
                            Ok(rt) => rt,
                            Err(e) => {
                                res.extend((0..count).map(|_| Err(AiError::Service(e.to_string()))));
                                return res;
                            }
                        };
                        for job in mine {
                            if chunk == 1 {
                                res.push(self.one(&rt, &self.instruction, &job[0], TIMEOUT));
                                continue;
                            }
                            let texts: Vec<&str> = job
                                .iter()
                                .filter_map(|i| match i {
                                    Item::Text(t) => Some(*t),
                                    Item::Jpeg(_) => None,
                                })
                                .collect();
                            let body = json!({ "model": self.model, "input": texts, "encoding_format": "float" });
                            match self.post(&rt, &body, TIMEOUT) {
                                Ok(v) if v.len() == job.len() => {
                                    res.extend(v.iter().map(|x| self.store_form(x)));
                                }
                                Ok(_) => res.extend(job.iter().map(|_| {
                                    Err(AiError::Service(
                                        "the service gave a different number of vectors".into(),
                                    ))
                                })),
                                Err(e) => {
                                    let msg = e.to_string();
                                    res.extend(job.iter().map(|_| Err(AiError::Service(msg.clone()))));
                                }
                            }
                        }
                        res
                    });
                    (h, count)
                })
                .collect();
            for (h, count) in handles {
                match h.join() {
                    Ok(r) => out.extend(r),
                    Err(_) => {
                        out.extend(
                            (0..count).map(|_| Err(AiError::Service("worker failed".into()))),
                        );
                    }
                }
            }
        });
        out
    }
}

/// Text fields per description of the case: fields of type string that are no key. What a
/// description declares as number, time or identifier is no language and stays out.
pub fn text_fields(c: &rusqlite::Connection) -> Result<HashMap<String, Vec<String>>> {
    let mut out = HashMap::new();
    let mut st = c.prepare("SELECT id, yaml FROM descriptions ORDER BY id")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for r in rows {
        let (id, yaml) = r?;
        if let Ok(d) = flown6_catalog::parse_yaml(&yaml) {
            let fields: Vec<String> = d
                .fields
                .iter()
                .filter(|(_, f)| f.ty == flown6_catalog::FieldType::String && !f.key)
                .map(|(k, _)| k.clone())
                .collect();
            out.insert(id, fields);
        }
    }
    Ok(out)
}

/// Is this value something a person wrote or reads, rather than a timestamp, an address or
/// an identifier?
fn is_language(s: &str) -> bool {
    let b = s.as_bytes();
    let iso_time = b.len() >= 19
        && b[4] == b'-'
        && b[7] == b'-'
        && (b[10] == b'T' || b[10] == b' ')
        && b[..4].iter().all(u8::is_ascii_digit);
    let hex = s.len() >= 32 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    let one_word = !s.contains(char::is_whitespace);
    let digits = s.chars().filter(char::is_ascii_digit).count();
    let address = one_word && (s.contains('@') || digits * 3 > s.chars().count());
    let blob = one_word && s.len() >= 80 && !s.contains('/');
    s.chars().count() >= 2 && !(iso_time || hex || address || blob)
}

/// The text of a record that is embedded: its text fields, one per line with their name.
/// `fields`: the text fields of its description ([`text_fields`]); without them every text
/// value of the record. Values that are no language stay out. `None` if the values have
/// fewer than `min_chars` letters together.
pub fn text_of(data: &J, fields: Option<&[String]>, min_chars: usize) -> Option<String> {
    fn walk(name: &str, v: &J, out: &mut String, letters: &mut usize) {
        if out.chars().count() >= MAX_TEXT {
            return;
        }
        match v {
            J::String(s) => {
                let s = s.trim();
                if !is_language(s) {
                    return;
                }
                *letters += s.chars().filter(|c| c.is_alphabetic()).count();
                if !out.is_empty() {
                    out.push('\n');
                }
                if !name.is_empty() {
                    out.push_str(name);
                    out.push_str(": ");
                }
                out.push_str(s);
            }
            J::Object(m) => {
                for (k, v) in m {
                    walk(k, v, out, letters);
                }
            }
            J::Array(a) => {
                for v in a.iter().take(20) {
                    walk(name, v, out, letters);
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    let mut letters = 0;
    match (fields, data.as_object()) {
        (Some(fields), Some(obj)) => {
            for f in fields {
                if let Some(v) = obj.get(f) {
                    walk(f, v, &mut out, &mut letters);
                }
            }
        }
        _ => walk("", data, &mut out, &mut letters),
    }
    let out: String = out.chars().take(MAX_TEXT).collect();
    (letters >= min_chars.max(1)).then_some(out)
}

pub struct Options<'a> {
    pub case: &'a Path,
    pub vectors: &'a Path,
    /// Sidecar with the consent of the case and the activity log (who sent case data where);
    /// `None`: no entry, and no cloud service.
    pub sidecar: Option<&'a Path>,
    pub settings: &'a AiSettings,
    pub author: &'a str,
    /// `text` or `images`; `None`: both.
    pub only: Option<&'a str>,
    /// Throw away what is there (another model) and compute everything again.
    pub redo: bool,
    /// At most this many new vectors (trying things out).
    pub limit: Option<u64>,
    /// Vector files of the same contents (the exhibits of a case folder): what is there with
    /// the same model is copied instead of asked from the service again.
    pub reuse: &'a [PathBuf],
}

/// What `flowN6 embed <path>` and Processing work on.
pub struct Target {
    /// The file with the records: a case file, or the index of a case folder.
    pub case: PathBuf,
    pub vectors: PathBuf,
    pub sidecar: PathBuf,
    /// Vector files of the exhibits, for a case folder.
    pub reuse: Vec<PathBuf>,
}

/// A case file, or a case folder with several exhibits. The folder gets one vector file next
/// to its index (the records there carry the keys of the case); vectors the exhibits already
/// have are taken over.
pub fn target(path: &Path) -> Result<Target> {
    use flown6_case::fall;
    if !fall::is_fall(path) {
        if path.is_dir() {
            return Err(AiError::Input(format!(
                "{} is neither a case file nor a case folder",
                path.display()
            )));
        }
        return Ok(Target {
            case: path.to_path_buf(),
            vectors: default_vectors(path),
            sidecar: flown6_case::store::default_notes(path),
            reuse: Vec::new(),
        });
    }
    let f = fall::Fall::open(path).map_err(|e| AiError::Input(e.to_string()))?;
    let index = f.index_path();
    if !index.is_file() {
        return Err(AiError::Input(
            "the case has no index yet; open it once or add an exhibit, then create the embeddings"
                .into(),
        ));
    }
    let reuse = f
        .manifest
        .exhibits
        .iter()
        .map(|e| default_vectors(&f.case_path(e)))
        .filter(|p| p.is_file())
        .collect();
    Ok(Target {
        vectors: default_vectors(&index),
        sidecar: f.dir.join(fall::NOTES),
        case: index,
        reuse,
    })
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub model: String,
    pub dimensions: usize,
    pub format: String,
    pub texts_new: u64,
    pub texts_known: u64,
    pub texts_skipped: u64,
    pub images_new: u64,
    pub images_known: u64,
    pub errors: u64,
    /// Vectors taken over from the exhibits of a case folder.
    pub reused: u64,
    /// Why images were left out, if they were.
    pub images_note: Option<String>,
    pub first_error: Option<String>,
    pub seconds: f64,
    pub cancelled: bool,
}

struct Pending {
    key: String,
    records: Vec<String>,
    text: String,
    jpeg: Vec<u8>,
}

/// Sends one round to the service and stores what came back. Returns how many worked.
fn flush(
    e: &Embedder<'_>,
    store: &VectorStore,
    kind: Kind,
    pending: &mut Vec<Pending>,
    sum: &mut Summary,
) -> Result<u64> {
    if pending.is_empty() {
        return Ok(0);
    }
    let items: Vec<Item<'_>> = pending
        .iter()
        .map(|p| match kind {
            Kind::Text => Item::Text(&p.text),
            Kind::Image => Item::Jpeg(&p.jpeg),
        })
        .collect();
    let results = e.documents(&items);
    drop(items);
    let mut ok = 0;
    store.begin()?;
    let write = (|| -> Result<()> {
        for (p, r) in pending.iter().zip(results) {
            match r {
                Ok(v) => {
                    let id = store.insert(kind, &p.key, &v)?;
                    for rk in &p.records {
                        store.add_ref(rk, id)?;
                    }
                    ok += 1;
                }
                // Cut off by cancelling: not an error of the service; the run ends.
                Err(AiError::Cancelled) => {}
                Err(err) => {
                    sum.errors += 1;
                    sum.first_error.get_or_insert_with(|| err.to_string());
                }
            }
        }
        store.commit()?;
        Ok(())
    })();
    if let Err(err) = write {
        store.rollback();
        return Err(err);
    }
    match kind {
        Kind::Text => sum.texts_new += ok,
        Kind::Image => sum.images_new += ok,
    }
    pending.clear();
    Ok(ok)
}

/// Vectors found in the files of the exhibits, waiting to be written.
#[derive(Default)]
struct Reused {
    items: Vec<(String, Vec<u8>, Vec<String>)>,
    index: HashMap<String, usize>,
}

impl Reused {
    fn push(&mut self, key: String, vec: Vec<u8>, records: Vec<String>) {
        self.index.insert(key.clone(), self.items.len());
        self.items.push((key, vec, records));
    }
}

fn flush_reused(
    store: &VectorStore,
    kind: Kind,
    reused: &mut Reused,
    sum: &mut Summary,
) -> Result<()> {
    if reused.items.is_empty() {
        return Ok(());
    }
    store.begin()?;
    let write = (|| -> Result<()> {
        for (key, vec, records) in &reused.items {
            let id = store.insert(kind, key, vec)?;
            for rk in records {
                store.add_ref(rk, id)?;
            }
        }
        store.commit()?;
        Ok(())
    })();
    if let Err(err) = write {
        store.rollback();
        return Err(err);
    }
    sum.reused += reused.items.len() as u64;
    reused.items.clear();
    reused.index.clear();
    Ok(())
}

fn flush_refs(store: &VectorStore, refs: &mut Vec<(String, i64)>) -> Result<()> {
    if refs.is_empty() {
        return Ok(());
    }
    store.begin()?;
    let write = (|| -> Result<()> {
        for (rk, vid) in refs.iter() {
            store.add_ref(rk, *vid)?;
        }
        store.commit()?;
        Ok(())
    })();
    if let Err(err) = write {
        store.rollback();
        return Err(err);
    }
    refs.clear();
    Ok(())
}

/// Cloud hosts of the embedding service that this case (its sidecar) has not approved (ADR 0080
/// addendum 2026-12-26). Local services need no consent, and the sidecar is then not opened.
pub fn case_missing_consent(sidecar: &Path, s: &AiSettings) -> Result<Vec<String>> {
    let hosts = s.embeddings_cloud_hosts();
    // Without a sidecar nothing was approved; asking must not create one.
    if hosts.is_empty() || !sidecar.is_file() {
        return Ok(hosts);
    }
    let notes = flown6_case::notes::Notes::open_unbound(sidecar)?;
    let mut out = Vec::new();
    for h in hosts {
        if notes.embed_consent(&h)?.is_none() {
            out.push(h);
        }
    }
    Ok(out)
}

/// Grants the consent of this case for the embedding service (the explicit act of a person:
/// checkbox in Processing, `--approve-cloud`), logged as `ai.consent`. Returns the hosts granted
/// now.
pub fn grant_case_consent(sidecar: &Path, s: &AiSettings, author: &str) -> Result<Vec<String>> {
    let missing = case_missing_consent(sidecar, s)?;
    if !missing.is_empty() {
        let notes = flown6_case::notes::Notes::open_unbound(sidecar)?;
        for h in &missing {
            notes.set_embed_consent(h, true, author)?;
        }
    }
    Ok(missing)
}

/// Refuses a cloud service that the settings or the case (`case_missing`) have not approved.
fn check_consent(s: &AiSettings, case_missing: &[String]) -> Result<()> {
    let missing = s.embeddings_missing_consent();
    if !missing.is_empty() {
        return Err(AiError::Input(format!(
            "sending case data to {} has not been approved (AI settings)",
            missing.join(", ")
        )));
    }
    if !case_missing.is_empty() {
        return Err(AiError::Input(format!(
            "sending the content of this case to {} has not been approved for this case",
            case_missing.join(", ")
        )));
    }
    Ok(())
}

pub fn run(
    o: &Options<'_>,
    progress: &mut dyn FnMut(&Progress),
    log: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> Result<Summary> {
    let started = std::time::Instant::now();
    let s = o.settings;
    // Before any connection.
    let case_missing = match o.sidecar {
        Some(p) => case_missing_consent(p, s)?,
        None => s.embeddings_cloud_hosts(),
    };
    check_consent(s, &case_missing)?;
    let mut e = Embedder::new(s, None)?;
    e.cancel = Some(cancel);
    let rt = crate::runtime()?;
    // Until the service answered the status would show nothing; say what is going on.
    progress(&Progress {
        phase: "probe".into(),
        done: 0,
        total: 0,
        current: String::new(),
    });
    let dimensions = match e.probe(&rt) {
        Ok(d) => d,
        Err(AiError::Cancelled) => {
            return Ok(Summary {
                model: e.model.clone(),
                cancelled: true,
                seconds: started.elapsed().as_secs_f64(),
                ..Default::default()
            });
        }
        Err(err) => return Err(err),
    };
    let model = Model {
        model: e.model.clone(),
        dimensions,
        format: e.format.as_str().into(),
        instruction: e.instruction.clone(),
    };
    let c = flown6_case::open_read_only_with(o.case, true)?;
    let store = VectorStore::open(o.vectors)?;
    if o.redo {
        store.clear()?;
    } else if let Some(have) = store.model()?
        && have != model
    {
        return Err(AiError::Input(format!(
            "the embeddings of this case were made with {} ({} dimensions, {}); compute them again to change the model",
            have.model, have.dimensions, have.format
        )));
    }
    store.set_model(&model)?;
    // Only files made with the same model have vectors that fit.
    let donors: Vec<VectorStore> = o
        .reuse
        .iter()
        .filter(|p| p.as_path() != o.vectors)
        .filter_map(|p| VectorStore::open_read(p).ok().flatten())
        .filter(|d| d.model().ok().flatten().as_ref() == Some(&model))
        .collect();
    let borrow = |kind: Kind, key: &str| -> Option<Vec<u8>> {
        donors
            .iter()
            .find_map(|d| d.vector(kind, key).ok().flatten())
    };
    if !donors.is_empty() {
        log(&format!(
            "taking over what {} exhibit(s) already have",
            donors.len()
        ));
    }
    log(&format!(
        "model {} · {} dimensions · form `{}` · {} requests at a time",
        model.model, model.dimensions, model.format, e.parallel
    ));
    if let Some(sidecar) = o.sidecar {
        let notes = flown6_case::notes::Notes::open_unbound(sidecar)?;
        notes.log(
            o.author,
            "ai.embed",
            None,
            Some(&format!(
                "model {} ({} dimensions) → {}",
                model.model,
                model.dimensions,
                flown6_net::llm::Endpoint::parse(&s.embeddings.endpoint.base_url)
                    .map(|ep| ep.authority())
                    .unwrap_or_default()
            )),
        )?;
    }
    let mut sum = Summary {
        model: model.model.clone(),
        dimensions,
        format: model.format.clone(),
        ..Default::default()
    };
    let round = e.parallel * if e.format == Format::Input { BATCH } else { 4 };
    let remaining = |sum: &Summary| -> Option<usize> {
        o.limit.map(|l| {
            l.saturating_sub(sum.texts_new + sum.images_new)
                .min(usize::MAX as u64) as usize
        })
    };
    let mut failed_rounds = 0u32;
    let mut gave_up = false;

    // ---------------------------------------------------------------- Texts
    if o.only.is_none_or(|x| x == "text") && remaining(&sum) != Some(0) {
        let total =
            c.query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, i64>(0))? as u64;
        let min_chars = s.embeddings.min_chars as usize;
        let fields = text_fields(&c)?;
        let mut done = 0u64;
        let mut last = 0i64;
        let mut pending: Vec<Pending> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut known_refs: Vec<(String, i64)> = Vec::new();
        let mut reused = Reused::default();
        let mut st = c.prepare(
            "SELECT id, record_key, data, description_id FROM artifacts WHERE id > ?1 \
             AND error IS NULL ORDER BY id LIMIT 2000",
        )?;
        'texts: loop {
            if cancel.load(Ordering::Relaxed) || remaining(&sum) == Some(0) {
                break;
            }
            let rows: Vec<(i64, Option<String>, String, String)> = st
                .query_map([last], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?;
            if rows.is_empty() {
                break;
            }
            for (id, record_key, data, description_id) in rows {
                last = id;
                done += 1;
                let Some(record_key) = record_key else {
                    continue;
                };
                let text = serde_json::from_str::<J>(&data).ok().and_then(|d| {
                    text_of(
                        &d,
                        fields.get(&description_id).map(Vec::as_slice),
                        min_chars,
                    )
                });
                let Some(text) = text else {
                    sum.texts_skipped += 1;
                    continue;
                };
                let key = crate::sha256_hex(text.as_bytes());
                if let Some(i) = index.get(&key) {
                    pending[*i].records.push(record_key);
                    continue;
                }
                if let Some(i) = reused.index.get(&key) {
                    reused.items[*i].2.push(record_key);
                    continue;
                }
                if let Some(vid) = store.vector_id(Kind::Text, &key)? {
                    known_refs.push((record_key, vid));
                    sum.texts_known += 1;
                    continue;
                }
                if let Some(vec) = borrow(Kind::Text, &key) {
                    reused.push(key, vec, vec![record_key]);
                    continue;
                }
                index.insert(key.clone(), pending.len());
                pending.push(Pending {
                    key,
                    records: vec![record_key],
                    text,
                    jpeg: vec![],
                });
                let cap = remaining(&sum).map_or(round, |r| round.min(r).max(1));
                if pending.len() >= cap {
                    flush_refs(&store, &mut known_refs)?;
                    if cancel.load(Ordering::Relaxed) || remaining(&sum) == Some(0) {
                        break 'texts;
                    }
                    let ok = flush(&e, &store, Kind::Text, &mut pending, &mut sum)?;
                    index.clear();
                    failed_rounds = if ok == 0 { failed_rounds + 1 } else { 0 };
                    if failed_rounds >= MAX_FAILED_ROUNDS {
                        gave_up = true;
                        break 'texts;
                    }
                    progress(&Progress {
                        phase: "embed-text".into(),
                        done,
                        total,
                        current: String::new(),
                    });
                    if remaining(&sum) == Some(0) {
                        break 'texts;
                    }
                }
            }
            flush_refs(&store, &mut known_refs)?;
            if !reused.items.is_empty() {
                flush_reused(&store, Kind::Text, &mut reused, &mut sum)?;
                progress(&Progress {
                    phase: "embed-text".into(),
                    done,
                    total,
                    current: String::new(),
                });
            }
        }
        flush_refs(&store, &mut known_refs)?;
        flush_reused(&store, Kind::Text, &mut reused, &mut sum)?;
        if !gave_up && !cancel.load(Ordering::Relaxed) && remaining(&sum) != Some(0) {
            if let Some(rem) = remaining(&sum) {
                pending.truncate(rem);
            }
            flush(&e, &store, Kind::Text, &mut pending, &mut sum)?;
        }
        progress(&Progress {
            phase: "embed-text".into(),
            done,
            total,
            current: String::new(),
        });
    }

    // ---------------------------------------------------------------- Images
    let want_images = s.embeddings.images && o.only.is_none_or(|x| x == "images");
    if want_images && e.format == Format::Input {
        sum.images_note =
            Some("the service does not take the `messages` form, so it cannot embed images".into());
    } else if want_images
        && !gave_up
        && !cancel.load(Ordering::Relaxed)
        && remaining(&sum) != Some(0)
    {
        let total = c.query_row(
            "SELECT count(*) FROM media WHERE thumb IS NOT NULL AND mime LIKE 'image/%'",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let mut done = 0u64;
        let mut last = String::new();
        let mut pending: Vec<Pending> = Vec::new();
        let mut known_refs: Vec<(String, i64)> = Vec::new();
        let mut reused = Reused::default();
        let img_round = e.parallel * 4;
        let mut st = c.prepare(
            "SELECT sha256, thumb FROM media WHERE sha256 > ?1 AND thumb IS NOT NULL \
             AND mime LIKE 'image/%' ORDER BY sha256 LIMIT 500",
        )?;
        let mut refs = c.prepare(
            "SELECT DISTINCT a.record_key FROM artifact_media am JOIN artifacts a ON a.id = am.artifact_id \
             WHERE am.media_sha256 = ?1 AND a.record_key IS NOT NULL LIMIT 1000",
        )?;
        failed_rounds = 0;
        'images: loop {
            if cancel.load(Ordering::Relaxed) || remaining(&sum) == Some(0) {
                break;
            }
            let rows: Vec<(String, Vec<u8>)> = st
                .query_map([&last], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            if rows.is_empty() {
                break;
            }
            for (sha, thumb) in rows {
                last.clone_from(&sha);
                done += 1;
                let records: Vec<String> = refs
                    .query_map([&sha], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                if records.is_empty() {
                    continue;
                }
                if let Some(vid) = store.vector_id(Kind::Image, &sha)? {
                    for rk in records {
                        known_refs.push((rk, vid));
                    }
                    sum.images_known += 1;
                    continue;
                }
                if let Some(vec) = borrow(Kind::Image, &sha) {
                    reused.push(sha, vec, records);
                    continue;
                }
                pending.push(Pending {
                    key: sha,
                    records,
                    text: String::new(),
                    jpeg: thumb,
                });
                let cap = remaining(&sum).map_or(img_round, |r| img_round.min(r).max(1));
                if pending.len() >= cap {
                    flush_refs(&store, &mut known_refs)?;
                    if cancel.load(Ordering::Relaxed) || remaining(&sum) == Some(0) {
                        break 'images;
                    }
                    let first = sum.images_new == 0 && sum.images_known == 0;
                    let ok = flush(&e, &store, Kind::Image, &mut pending, &mut sum)?;
                    if ok == 0 && first {
                        // The very first images all failed: the model takes no images.
                        sum.images_note = Some(format!(
                            "the service refused images: {}",
                            sum.first_error.clone().unwrap_or_default()
                        ));
                        break 'images;
                    }
                    failed_rounds = if ok == 0 { failed_rounds + 1 } else { 0 };
                    if failed_rounds >= MAX_FAILED_ROUNDS {
                        gave_up = true;
                        break 'images;
                    }
                    progress(&Progress {
                        phase: "embed-images".into(),
                        done,
                        total,
                        current: String::new(),
                    });
                    if remaining(&sum) == Some(0) {
                        break 'images;
                    }
                }
            }
            flush_refs(&store, &mut known_refs)?;
            if !reused.items.is_empty() {
                flush_reused(&store, Kind::Image, &mut reused, &mut sum)?;
                progress(&Progress {
                    phase: "embed-images".into(),
                    done,
                    total,
                    current: String::new(),
                });
            }
        }
        flush_refs(&store, &mut known_refs)?;
        flush_reused(&store, Kind::Image, &mut reused, &mut sum)?;
        if !gave_up
            && sum.images_note.is_none()
            && !cancel.load(Ordering::Relaxed)
            && remaining(&sum) != Some(0)
            && !pending.is_empty()
        {
            if let Some(rem) = remaining(&sum) {
                pending.truncate(rem);
            }
            let first = sum.images_new == 0 && sum.images_known == 0;
            let ok = flush(&e, &store, Kind::Image, &mut pending, &mut sum)?;
            if ok == 0 && first {
                sum.images_note = Some(format!(
                    "the service refused images: {}",
                    sum.first_error.clone().unwrap_or_default()
                ));
            }
        }
        progress(&Progress {
            phase: "embed-images".into(),
            done,
            total,
            current: String::new(),
        });
    }

    sum.cancelled = cancel.load(Ordering::Relaxed);
    sum.seconds = started.elapsed().as_secs_f64();
    if gave_up {
        return Err(AiError::Service(format!(
            "stopped after {MAX_FAILED_ROUNDS} rounds without an answer: {}",
            sum.first_error.clone().unwrap_or_default()
        )));
    }
    Ok(sum)
}

/// Vector of a search query for the vectors of a case (`model`: what the file was made with).
/// The query text says something about the case: a cloud service gets it only if `approved` says
/// that the case approved this host (ADR 0080 addendum 2026-12-26).
pub fn query_vector(
    s: &AiSettings,
    approved: &dyn Fn(&str) -> bool,
    model: &Model,
    text: &str,
) -> Result<Vec<u8>> {
    let mut case_missing = s.embeddings_cloud_hosts();
    case_missing.retain(|h| !approved(h));
    check_consent(s, &case_missing)?;
    let format = if model.format == "input" {
        Format::Input
    } else {
        Format::Messages
    };
    let mut e = Embedder::new(s, Some(format))?;
    if e.model != model.model {
        return Err(AiError::Input(format!(
            "the embeddings of this case were made with {}, the settings name {}",
            model.model, e.model
        )));
    }
    e.dimensions = model.dimensions;
    let v = e.query(&crate::runtime()?, text)?;
    if v.len() != model.dimensions {
        return Err(AiError::Service(format!(
            "the service gave {} dimensions, the case has {}",
            v.len(),
            model.dimensions
        )));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_of_a_record_keeps_language_and_drops_identifiers() {
        let d = json!({
            "body": "See you at the station at eight",
            "sender": "Anna Example",
            "id": "550e8400-e29b-41d4-a716-446655440000",
            "hash": "9f86d081884c7d659a2feab0f1dcc8dd9f86d081884c7d65",
            "count": 3,
            "token": "x".repeat(90),
            "tags": ["travel", "x"],
            "timestamp": "2026-01-19T03:56:17.709Z",
            "thread": "41790000068@s.whatsapp.net",
            "phone": "+41790000068",
            "url": "https://example.org/news/station",
        });
        let t = text_of(&d, None, 10).expect("text");
        assert!(t.contains("body: See you at the station at eight"), "{t}");
        assert!(
            t.contains("sender: Anna Example") && t.contains("tags: travel"),
            "{t}"
        );
        assert!(t.contains("url: https://example.org/news/station"), "{t}");
        for gone in [
            "550e8400",
            "9f86d0",
            "xxxx",
            "2026-01-19",
            "whatsapp",
            "4179",
        ] {
            assert!(!t.contains(gone), "{gone} in {t}");
        }
        // Only the text fields of the description, in its order.
        let only = text_of(&d, Some(&["sender".into(), "body".into()]), 10).expect("text");
        assert_eq!(
            only,
            "sender: Anna Example\nbody: See you at the station at eight"
        );
        // Field names do not count as text: a record of identifiers has none.
        let technical = json!({ "direction": "Incoming", "thread": "41790000068@s.whatsapp.net" });
        assert!(text_of(&technical, None, 10).is_none());
        let long = text_of(&json!({ "body": "wort ".repeat(2000) }), None, 10).expect("text");
        assert_eq!(long.chars().count(), MAX_TEXT);
    }
}
