//! `flowN6 enrich` and `flowN6 ai …` (ADR 0071): AI enrichment of a case and the local models.
//! Thin layer over `flown6_ai`; the settings are the same `ai.json` as in FLOW.

use crate::out::{self, CliResult, input};
use flown6_ai::settings::AiSettings;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct EnrichArgs {
    /// Case file (`case.db`) or case folder with several exhibits.
    pub case: PathBuf,
    /// Image for media that are not in the media store.
    #[arg(long)]
    pub image: Option<PathBuf>,
    /// Only `transcribe` or only `translate`.
    #[arg(long, value_parser = ["transcribe", "translate"])]
    pub only: Option<String>,
    /// Try failed items again.
    #[arg(long)]
    pub redo_failed: bool,
    /// Configuration folder with `ai.json` (default: FLOW's).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Author in the activity log (default: user name).
    #[arg(long)]
    pub author: Option<String>,
    /// Approve, for this case, sending its content to the cloud services of the enrichment
    /// (recorded in the sidecar and the activity log). Without it a cloud service is refused
    /// unless the case approved it before (ADR 0071 addendum 2026-11-26).
    #[arg(long)]
    pub approve_cloud: bool,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

#[derive(clap::Args)]
pub struct EmbedArgs {
    /// Case file (`case.db`).
    pub case: PathBuf,
    /// Only `text` or only `images`.
    #[arg(long, value_parser = ["text", "images"])]
    pub only: Option<String>,
    /// Throw away existing embeddings (another model) and compute all again.
    #[arg(long)]
    pub redo: bool,
    /// At most this many new vectors (for trying things out).
    #[arg(long)]
    pub limit: Option<u64>,
    /// Do not create anything: search the existing embeddings for this text.
    #[arg(long)]
    pub query: Option<String>,
    /// Approve, for this case, sending its texts, thumbnails and search texts to a cloud embedding
    /// service (recorded in the sidecar and the activity log). Without it a cloud service is
    /// refused unless the case approved it before (ADR 0080 addendum 2026-12-26).
    #[arg(long)]
    pub approve_cloud: bool,
    /// Number of hits for `--query` (default 10).
    #[arg(long, default_value_t = 10)]
    pub hits: usize,
    /// Configuration folder with `ai.json` (default: FLOW's).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Author in the activity log (default: user name).
    #[arg(long)]
    pub author: Option<String>,
}

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub cmd: AiCmd,
    /// Configuration folder with `ai.json` (default: FLOW's).
    #[arg(long, global = true)]
    pub config_dir: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
pub enum AiCmd {
    /// Show the settings (without keys) and what this build can do.
    Config {
        /// Change settings: JSON as in `ai.json`, merged field by field.
        #[arg(long)]
        set: Option<String>,
    },
    /// Catalog and installed models.
    Models,
    /// Download a model of the catalog (resumes an interrupted download).
    Download {
        /// Model id (see `flowN6 ai models`).
        id: String,
    },
    /// Import a model package (`.flowmodel`) or a folder with `flow-model.json`.
    Import {
        /// The package file or folder.
        path: PathBuf,
    },
    /// Write an installed model as a package (for machines without internet).
    Export {
        /// Model id (see `flowN6 ai models`).
        id: String,
        /// Target package file (`.flowmodel`).
        dest: PathBuf,
    },
    /// Delete an installed model.
    Delete {
        /// Model id (see `flowN6 ai models`).
        id: String,
    },
    /// Transcribe audio files with the configured service (test); several files: one JSON line each.
    Transcribe {
        /// Audio files.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Language of the speech (e.g. `de`); default: detected.
        #[arg(long)]
        language: Option<String>,
    },
    /// Translate a text with the configured service (test).
    Translate {
        /// The text to translate.
        text: String,
        /// Target language (e.g. `en`); default from the settings.
        #[arg(long)]
        target: Option<String>,
    },
}

pub(super) fn cfg_dir(flag: Option<PathBuf>) -> Option<PathBuf> {
    flag.or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()))
}

fn author(a: Option<String>) -> String {
    super::author_or(a, "Examiner")
}

fn ai_err(e: flown6_ai::AiError) -> crate::out::CliError {
    match e {
        flown6_ai::AiError::Cancelled => out::abort(anyhow::anyhow!("cancelled")),
        e => input(anyhow::anyhow!(e.to_string())),
    }
}

pub fn enrich(a: EnrichArgs, json: bool) -> CliResult {
    let dir = cfg_dir(a.config_dir);
    let s = AiSettings::read(dir.as_deref());
    if !s.enabled {
        return Err(input(anyhow::anyhow!(
            "AI enrichment is switched off (FLOW › Settings › AI services, or `flowN6 ai config --set '{{\"enabled\":true}}'`)"
        )));
    }
    if !s.active() {
        return Err(input(anyhow::anyhow!(
            "AI enrichment is on, but neither transcription nor translation has a service (e.g. `flowN6 ai config --set '{{\"transcription\":{{\"provider\":\"local\"}}}}'`)"
        )));
    }
    let image = match &a.image {
        Some(p) => Some(super::open_image(p)?),
        None => None,
    };
    let with_image = image.is_some();
    // Case with several exhibits: case index and its sidecar, media from every exhibit's store.
    // Registered as reader: no build appends to the index in place while it is read here.
    let mut _reader = None;
    let (case, sidecar, stores): (PathBuf, PathBuf, Vec<flown6_case::store::MediaStore>) =
        if a.case.is_dir() && flown6_case::fall::is_fall(&a.case) {
            let f = flown6_case::fall::Fall::open(&a.case).map_err(input)?;
            super::settle_annotations(&f)?;
            _reader = f.index_reader(true).ok();
            let stores = f
                .manifest
                .exhibits
                .iter()
                .map(|e| flown6_case::store::MediaStore::for_case(&f.case_path(e)))
                .collect();
            (f.current_index(), f.notes_path(), stores)
        } else {
            (
                a.case.clone(),
                flown6_case::store::default_notes(&a.case),
                vec![flown6_case::store::MediaStore::for_case(&a.case)],
            )
        };
    let conn = flown6_case::open_read_only(&case).map_err(input)?;
    const MAX: u64 = 1 << 30;
    let reader = |sha: &str, _p: Option<&str>| -> Option<Vec<u8>> {
        for st in &stores {
            if let Some(d) = st.locate(sha).and_then(|l| l.read(MAX)) {
                return Some(d);
            }
        }
        let loc = flown6_view::hooks::media_location(&conn, sha)?;
        flown6_view::hooks::media_from_image(image.as_deref(), &loc, sha, MAX)
    };
    let who = author(a.author);
    if a.approve_cloud {
        let h = flown6_ai::enrich::grant_case_consent(&sidecar, &s, &who).map_err(ai_err)?;
        if !h.is_empty() {
            eprintln!("Consent for this case recorded: {}", h.join(", "));
        }
    } else if s.enrich_missing_consent().is_empty() {
        let missing = flown6_ai::enrich::case_missing_consent(&sidecar, &s).map_err(ai_err)?;
        if !missing.is_empty() {
            return Err(input(no_case_consent(&missing)));
        }
    }
    let opts = flown6_ai::enrich::Options {
        case: &case,
        sidecar: &sidecar,
        settings: &s,
        config_dir: dir.as_deref(),
        author: &who,
        media: &reader,
        redo_failed: a.redo_failed,
        only: a.only.as_deref(),
    };
    let cancel = crate::cancel::begin();
    let mut last = std::time::Instant::now();
    let mut progress = |p: &flown6_ai::enrich::Progress| {
        if last.elapsed().as_millis() >= 1000 {
            last = std::time::Instant::now();
            out::progress(&format!("{}: {} / {}", p.phase, p.done, p.total));
        }
    };
    let mut log = |l: &str| eprintln!("{l}");
    let sum = flown6_ai::enrich::run(&opts, &mut progress, &mut log, &cancel).map_err(ai_err)?;
    // Media that are not in the media store come only from the image: say how.
    if sum.transcripts.missing > 0 && !with_image {
        eprintln!(
            "Note: {} media are not in the media store – pass --image <image> to read them from the image.",
            sum.transcripts.missing
        );
    }
    if json {
        return out::json("enrich", &sum);
    }
    println!(
        "Transcripts: {} with text, {} without speech, {} failed · Translations: {} new, {} failed · {:.0} s audio in {:.0} s",
        sum.transcripts.ok,
        sum.transcripts.empty,
        sum.transcripts.failed,
        sum.translations.ok,
        sum.translations.failed,
        sum.audio_seconds,
        sum.elapsed_ms as f64 / 1000.0
    );
    Ok(())
}

/// The refusal of a cloud service the case has not approved, with the option that approves it.
fn no_case_consent(hosts: &[String]) -> anyhow::Error {
    anyhow::anyhow!(
        "sending the content of this case to {} has not been approved for this case; nothing was sent. Pass --approve-cloud to approve it (recorded in the activity log)",
        hosts.join(", ")
    )
}

/// [`embed_consent`] before a run with `--embed` starts: a missing option must not show after hours.
pub(super) fn check_embed_consent(
    case: &Path,
    dir: Option<&Path>,
    approve: bool,
) -> Result<(), crate::out::CliError> {
    let s = AiSettings::read(dir);
    if approve || !s.embeddings_active() {
        return Ok(());
    }
    embed_consent(&flown6_case::store::default_notes(case), &s, "", false)
}

/// Consent of the case for a cloud embedding service: recorded with `--approve-cloud`, otherwise it
/// must be there already. The library refuses as well; here the message names the option.
fn embed_consent(
    sidecar: &Path,
    s: &AiSettings,
    who: &str,
    approve: bool,
) -> Result<(), crate::out::CliError> {
    use flown6_ai::embed::{case_missing_consent, grant_case_consent};
    if approve {
        let h = grant_case_consent(sidecar, s, who).map_err(ai_err)?;
        if !h.is_empty() {
            eprintln!("Consent for this case recorded: {}", h.join(", "));
        }
        return Ok(());
    }
    let missing = case_missing_consent(sidecar, s).map_err(ai_err)?;
    if missing.is_empty() {
        return Ok(());
    }
    Err(input(no_case_consent(&missing)))
}

/// Creates the embeddings of `case` with the settings in `dir`; used by `flowN6 embed` and
/// `flowN6 run --embed`.
pub fn embed_case(
    case: &Path,
    dir: Option<&Path>,
    author_name: Option<String>,
    only: Option<&str>,
    redo: bool,
    limit: Option<u64>,
    approve_cloud: bool,
) -> Result<flown6_ai::embed::Summary, crate::out::CliError> {
    let s = AiSettings::read(dir);
    if !s.embeddings_active() {
        return Err(input(anyhow::anyhow!(
            "Embeddings are switched off. Set a service, e.g. `flowN6 ai config --set '{{\"enabled\":true,\"embeddings\":{{\"provider\":\"endpoint\",\"endpoint\":{{\"baseUrl\":\"http://host:8000/v1\",\"model\":\"Qwen/Qwen3-VL-Embedding-2B\"}}}}}}'`"
        )));
    }
    if let Some(o) = only
        && !matches!(o, "text" | "images")
    {
        return Err(input(anyhow::anyhow!("--only expects `text` or `images`")));
    }
    // A case folder with several exhibits: its index gets the vectors, and what the exhibits
    // already have is taken over.
    let t = flown6_ai::embed::target(case).map_err(ai_err)?;
    let who = author(author_name);
    embed_consent(&t.sidecar, &s, &who, approve_cloud)?;
    let opts = flown6_ai::embed::Options {
        case: &t.case,
        vectors: &t.vectors,
        sidecar: Some(&t.sidecar),
        settings: &s,
        author: &who,
        only,
        redo,
        limit,
        reuse: &t.reuse,
    };
    let cancel = crate::cancel::begin();
    let mut last = std::time::Instant::now();
    let mut progress = |p: &flown6_ai::enrich::Progress| {
        if last.elapsed().as_millis() >= 2000 {
            last = std::time::Instant::now();
            out::progress(&format!("{}: {} / {}", p.phase, p.done, p.total));
        }
    };
    let mut log = |l: &str| eprintln!("{l}");
    flown6_ai::embed::run(&opts, &mut progress, &mut log, &cancel).map_err(ai_err)
}

pub fn print_embed_summary(sum: &flown6_ai::embed::Summary) {
    println!(
        "Embeddings: {} texts new, {} already there, {} records without enough text · {} images new, {} already there · {} taken over from exhibits · {} failed · {:.0} s",
        sum.texts_new,
        sum.texts_known,
        sum.texts_skipped,
        sum.images_new,
        sum.images_known,
        sum.reused,
        sum.errors,
        sum.seconds
    );
    if let Some(n) = &sum.images_note {
        eprintln!("Images left out: {n}");
    }
    if let Some(e) = &sum.first_error {
        eprintln!("First error: {e}");
    }
}

pub fn embed(a: EmbedArgs, json: bool) -> CliResult {
    let dir = cfg_dir(a.config_dir.clone());
    if let Some(q) = &a.query {
        return embed_query(&a, dir.as_deref(), q, json);
    }
    let sum = embed_case(
        &a.case,
        dir.as_deref(),
        a.author.clone(),
        a.only.as_deref(),
        a.redo,
        a.limit,
        a.approve_cloud,
    )?;
    if json {
        return out::json("embed", &sum);
    }
    print_embed_summary(&sum);
    Ok(())
}

/// `flowN6 embed <case> --query …`: the records closest in meaning.
fn embed_query(a: &EmbedArgs, dir: Option<&Path>, q: &str, json: bool) -> CliResult {
    use flown6_case::vectors::{Kind, VectorStore};
    let t = flown6_ai::embed::target(&a.case).map_err(ai_err)?;
    let kind = match a.only.as_deref() {
        None => None,
        Some("text") => Some(Kind::Text),
        Some("images") => Some(Kind::Image),
        Some(_) => {
            return Err(input(anyhow::anyhow!("--only expects `text` or `images`")));
        }
    };
    let s = AiSettings::read(dir);
    let store = VectorStore::open_read(&t.vectors)
        .map_err(input)?
        .ok_or_else(|| {
            input(anyhow::anyhow!(
                "this case has no embeddings yet (`flowN6 embed <case>`)"
            ))
        })?;
    let model = store
        .model()
        .map_err(input)?
        .ok_or_else(|| input(anyhow::anyhow!("this case has no embeddings yet")))?;
    let started = std::time::Instant::now();
    embed_consent(&t.sidecar, &s, &author(a.author.clone()), a.approve_cloud)?;
    let missing = flown6_ai::embed::case_missing_consent(&t.sidecar, &s).map_err(ai_err)?;
    let approved = |h: &str| !missing.iter().any(|m| m == h);
    let qv = flown6_ai::embed::query_vector(&s, &approved, &model, q).map_err(ai_err)?;
    let asked = started.elapsed();
    let hits = store
        .search(&qv, kind, a.hits.clamp(1, 1000), &[])
        .map_err(input)?;
    let searched = started.elapsed() - asked;
    let conn = flown6_case::open_read_only(&t.case).map_err(input)?;
    let mut rows = Vec::new();
    for h in &hits {
        let records = store.records_of(h.vector_id, 3).map_err(input)?;
        let text: Option<String> = records.first().and_then(|rk| {
            conn.query_row(
                "SELECT data FROM artifacts WHERE record_key = ?1 LIMIT 1",
                [rk],
                |r| r.get::<_, String>(0),
            )
            .ok()
        });
        let preview = text
            .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
            .and_then(|d| flown6_ai::embed::text_of(&d, None, 1))
            .map(|t| t.replace('\n', " · ").chars().take(160).collect::<String>())
            .unwrap_or_default();
        rows.push(serde_json::json!({
            "score": (f64::from(h.score) * 1000.0).round() / 1000.0,
            "kind": h.kind.as_str(),
            "key": h.key,
            "records": records,
            "preview": preview,
        }));
    }
    if json {
        return out::json(
            "embed-query",
            &serde_json::json!({ "hits": rows, "model": model, "queryMs": asked.as_millis() as u64, "searchMs": searched.as_millis() as u64 }),
        );
    }
    for r in &rows {
        println!(
            "{:.3}  {:<5}  {}  {}",
            r["score"].as_f64().unwrap_or(0.0),
            r["kind"].as_str().unwrap_or(""),
            r["records"][0]
                .as_str()
                .unwrap_or(r["key"].as_str().unwrap_or("")),
            r["preview"].as_str().unwrap_or("")
        );
    }
    eprintln!(
        "{} hits · query vector {} ms · search {} ms",
        rows.len(),
        asked.as_millis(),
        searched.as_millis()
    );
    Ok(())
}

fn models_dir(s: &AiSettings, dir: Option<&Path>) -> Result<PathBuf, crate::out::CliError> {
    s.models_dir(dir).ok_or_else(|| {
        input(anyhow::anyhow!(
            "no models folder (configuration folder unknown)"
        ))
    })
}

/// Key paths of the patch `set` (`transcription.provder`) that the settings do not have after
/// the merge (`merged`). `null` (unset an optional value) is always accepted.
fn unknown_keys(set: &serde_json::Value, merged: &serde_json::Value, prefix: &str) -> Vec<String> {
    let Some(obj) = set.as_object() else {
        return vec![];
    };
    let mut out = vec![];
    for (k, v) in obj {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match merged.get(k) {
            Some(m) if v.is_object() && m.is_object() => out.extend(unknown_keys(v, m, &path)),
            Some(_) => {}
            None if v.is_null() => {}
            None => out.push(path),
        }
    }
    out
}

pub fn run(a: Args, json: bool) -> CliResult {
    let dir = cfg_dir(a.config_dir);
    let mut s = AiSettings::read(dir.as_deref());
    match a.cmd {
        AiCmd::Config { set } => {
            if let Some(set) = set {
                let d = dir
                    .as_deref()
                    .ok_or_else(|| input(anyhow::anyhow!("no configuration folder")))?;
                let v: serde_json::Value = serde_json::from_str(&set).map_err(|e| {
                    flown6_log::report_any!(e);
                    input(anyhow::anyhow!("--set: {e}"))
                })?;
                s.merge_from_ui(&v).map_err(|e| {
                    flown6_log::report_any!(e);
                    input(anyhow::anyhow!(e))
                })?;
                // A misspelled key would otherwise be dropped silently by the merge.
                let merged = serde_json::to_value(&s).map_err(crate::out::internal)?;
                let unknown = unknown_keys(&v, &merged, "");
                if !unknown.is_empty() {
                    return Err(input(anyhow::anyhow!(
                        "--set: unknown setting(s): {} (nothing was changed; `flowN6 ai config --json` shows the settings)",
                        unknown.join(", ")
                    )));
                }
                s.write(d).map_err(input)?;
            }
            let v = serde_json::json!({
                "settings": s.public(),
                "modelsDir": s.models_dir(dir.as_deref()),
                "capabilities": flown6_ai::service::capabilities(),
                "missingConsent": s.missing_consent(),
            });
            if json {
                return out::json("ai-config", &v);
            }
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(())
        }
        AiCmd::Models => {
            let d = s.models_dir(dir.as_deref());
            let v = flown6_ai::models::catalog_json(d.as_deref());
            if json {
                // A list: JSONL, one model per line (CLI contract).
                for m in v.as_array().into_iter().flatten() {
                    out::jsonl(m)?;
                }
                return Ok(());
            }
            for m in v.as_array().into_iter().flatten() {
                println!(
                    "{:<26} {:<10} {:>6} MB  {}  {}",
                    m["id"].as_str().unwrap_or(""),
                    m["task"].as_str().unwrap_or(""),
                    m["sizeMb"].as_u64().unwrap_or(0),
                    if m["installed"] == true {
                        "installed"
                    } else {
                        "-        "
                    },
                    m["license"].as_str().unwrap_or("")
                );
            }
            Ok(())
        }
        AiCmd::Download { id } => {
            let d = models_dir(&s, dir.as_deref())?;
            let cancel = crate::cancel::begin();
            let mut progress = |p: &flown6_ai::models::Progress| {
                out::progress(&format!(
                    "{}: {} / {} MB",
                    p.file,
                    p.done >> 20,
                    p.total >> 20
                ));
            };
            let m = flown6_ai::models::download(&d, &id, &s.model_source, &mut progress, &cancel)
                .map_err(ai_err)?;
            if json {
                return out::json("ai-model", &m);
            }
            println!("{} installed · model SHA-256 {}", m.id, m.model_sha256());
            Ok(())
        }
        AiCmd::Import { path } => {
            if !path.exists() {
                return Err(input(anyhow::anyhow!("{}: not found", path.display())));
            }
            let d = models_dir(&s, dir.as_deref())?;
            let m = flown6_ai::models::import(&d, &path).map_err(ai_err)?;
            if json {
                return out::json("ai-model", &m);
            }
            println!("{} imported · model SHA-256 {}", m.id, m.model_sha256());
            Ok(())
        }
        AiCmd::Export { id, dest } => {
            let d = models_dir(&s, dir.as_deref())?;
            let dest = if dest.is_dir() {
                dest.join(format!("{id}.{}", flown6_ai::models::PACKAGE_EXT))
            } else {
                dest
            };
            let n = flown6_ai::models::export(&d, &id, &dest).map_err(ai_err)?;
            if json {
                return out::json(
                    "ai-model-export",
                    &serde_json::json!({ "id": id, "out": dest, "bytes": n }),
                );
            }
            println!("{} ({} MB)", dest.display(), n >> 20);
            Ok(())
        }
        AiCmd::Delete { id } => {
            let d = models_dir(&s, dir.as_deref())?;
            // Nothing there (typo in the id): say so instead of a silent success.
            if !flown6_ai::models::model_dir(&d, &id)
                .map_err(ai_err)?
                .exists()
            {
                return Err(input(anyhow::anyhow!("model not installed: {id}")));
            }
            flown6_ai::models::delete(&d, &id).map_err(ai_err)?;
            if json {
                return out::json("ai-model-delete", &serde_json::json!({ "deleted": id }));
            }
            println!("{id} deleted");
            Ok(())
        }
        AiCmd::Transcribe { files, language } => {
            if s.transcription.provider == flown6_ai::settings::Provider::Off {
                s.transcription.provider = flown6_ai::settings::Provider::Local;
            }
            let mut t = flown6_ai::enrich::transcriber(&s, dir.as_deref())
                .map_err(ai_err)?
                .ok_or_else(|| input(anyhow::anyhow!("transcription is off")))?;
            let many = files.len() > 1;
            for file in files {
                let bytes = match std::fs::read(&file) {
                    Ok(b) => b,
                    // Several files: one JSON line per file, also for one that cannot be read.
                    Err(e) if many => {
                        println!(
                            "{}",
                            serde_json::json!({"file": file, "error": e.to_string()})
                        );
                        continue;
                    }
                    Err(e) => return Err(input(anyhow::anyhow!("{}: {e}", file.display()))),
                };
                let name = file
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "audio".into());
                let started = std::time::Instant::now();
                let raw = match t.transcribe(
                    &flown6_ai::AudioInput {
                        bytes: &bytes,
                        filename: &name,
                        mime: None,
                    },
                    language.as_deref(),
                ) {
                    Ok(r) => r,
                    Err(e) if many => {
                        println!(
                            "{}",
                            serde_json::json!({"file": file, "error": e.to_string()})
                        );
                        continue;
                    }
                    Err(e) => return Err(ai_err(e)),
                };
                let mut segs = raw.segments.clone();
                let flags = flown6_ai::quality::check(&mut segs);
                let v = serde_json::json!({
                    "file": file,
                    "language": raw.language, "languageProb": raw.language_prob,
                    "durationS": raw.duration_s, "segments": segs, "flags": flags,
                    "text": flown6_ai::quality::text(&segs),
                    "provenance": t.provenance(), "elapsedMs": started.elapsed().as_millis() as u64,
                });
                if many {
                    println!("{v}");
                } else if json {
                    return out::json("ai-transcript", &v);
                } else {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                }
            }
            Ok(())
        }
        AiCmd::Translate { text, target } => {
            if s.translation.provider == flown6_ai::settings::Provider::Off {
                s.translation.provider = flown6_ai::settings::Provider::Local;
            }
            let target = target.unwrap_or_else(|| s.translation.target.clone());
            let mut t = flown6_ai::enrich::translator(&s, dir.as_deref())
                .map_err(ai_err)?
                .ok_or_else(|| input(anyhow::anyhow!("translation is off")))?;
            let started = std::time::Instant::now();
            let r = t
                .translate(
                    &[flown6_ai::TextItem {
                        text: text.clone(),
                        source: None,
                    }],
                    &target,
                )
                .map_err(ai_err)?;
            let v = serde_json::json!({
                "text": r.first().map(|x| x.text.clone()),
                "source": r.first().and_then(|x| x.source.clone()),
                "detected": flown6_ai::langid::detect(&text).map(|d| d.lang),
                "provenance": t.provenance(), "elapsedMs": started.elapsed().as_millis() as u64,
            });
            if json {
                return out::json("ai-translation", &v);
            }
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(())
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn unknown_setting_keys_are_found() {
        let mut s = flown6_ai::settings::AiSettings::default();
        let set = serde_json::json!({
            "enable": true,
            "enabled": true,
            "transcription": {"provder": "local", "provider": "local", "endpoint": {"apiKey": null}},
        });
        s.merge_from_ui(&set).unwrap();
        let merged = serde_json::to_value(&s).unwrap();
        assert_eq!(
            super::unknown_keys(&set, &merged, ""),
            vec!["enable".to_string(), "transcription.provder".to_string()]
        );
    }
}
