//! One enrichment run over a case (ADR 0071).
//!
//! 1. **Transcription** of the audio media: those attached to chat messages, and (scope "voice")
//!    recordings recognised by path or name — voice memos, dictations, call recordings,
//!    downloads of voice messages — without music, ringtones and system sounds; scope "all": every
//!    audio medium. Each medium (SHA-256) once; existing results are kept.
//! 2. **Translation** of chat texts and transcripts into the target language. Texts in the target
//!    language, too short ones and duplicates are left out; each text (SHA-256) is translated
//!    once, and every message that contains it points to that translation.
//!
//! Results go into the sidecar (`flown6_case::enrich`) one by one, so a cancelled run keeps what it
//! has done and the next one continues. The case file is only read.

use crate::settings::{AiSettings, Provider, Scope, TranslateApi};
use crate::{AiError, AudioInput, Result, TextItem, Transcriber, Translator, quality};
use flown6_case::enrich::{EnrichStore, Transcript, Translation, text_sha256};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{Value as J, json};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Audio file name extensions of recordings.
const AUDIO_EXT: &[&str] = &[
    "opus", "ogg", "oga", "amr", "m4a", "aac", "wav", "caf", "3gp", "3ga", "awb", "mp4a", "mp3",
    "wma", "flac", "aif", "aiff", "weba", "webm", "spx",
];

struct Patterns {
    voice: Regex,
    system: Regex,
    user: Regex,
    music: Regex,
}

/// Path patterns: voice messages and recordings,
/// system and app sounds, user folders, music.
fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let re = |s: &str| Regex::new(s).unwrap_or_else(|_| Regex::new("^$").unwrap_or_else(|_| unreachable!()));
        Patterns {
            voice: re(r"(?i)(/WhatsApp( Business)? Voice Notes/|/Telegram Audio/|/PTT-[0-9]|/AUD-[0-9]|PTT-[0-9]|com\.apple\.voicememos|/Recordings/|Sprachmemos|Voice Memos|/app_parts/PART_.*recording|/Signal/|voice_message|/Viber/media/|/Threema/|audio_message|/MessageAttachments/|\.opus$|\.amr$|\.caf$)"),
            system: re(r"(?i)(\.app/|\.bundle/|/System/Library/|/MobileAsset/|/Library/Audio/Tunings/|/var/containers/Bundle/|(^|/)(system|system_ext|product|vendor|apex)/(media|etc|app|priv-app|tts)/|/Frameworks/|Apple Loops|GarageBand|iMovie|UISounds|deskclock|ringtone|notification|alarm|/res/raw/|ui/audio|keyboard|/Library/Ringtones/|/WinSxS/|/Windows/Media/|/Program Files|/usr/share/sounds)"),
            user: re(r"(?i)(/Users/[^/]+/(Documents|Downloads|Desktop|Dokumente|Schreibtisch)/|/media/0/(Download|Documents|Recordings?|Sounds?|Voice ?Recorder|Call ?Record[^/]*|Aufnahmen)/|/Mobile Documents/|/Telegram Desktop/|/voice_messages/|/ViberPC/[^/]+/Media/|/Message/Media/|(sprachnachricht|sprachmemo|sprachnotiz|voice[ _-]?(memo|note|message)|aufnahme|recording|anruf|mitschnitt|diktat|call[ _-]?rec)[^/]*$)"),
            music: re(r"(?i)(/Music/|/Musik/|/H(ö|oe)rb(ü|ue)cher/|/Audiobooks?/|/Podcasts?/|/iTunes/|/Spotify/|/Ringtones/|/Notifications/|/Alarms/|/testdata/|/cache/)"),
        }
    })
}

fn ext_of(path: &str) -> String {
    path.rsplit('/')
        .next()
        .and_then(|n| n.rsplit_once('.').map(|x| x.1.to_ascii_lowercase()))
        .unwrap_or_default()
}

/// Is a (non-chat) audio file a recording to transcribe under scope "voice"?
pub fn is_voice_recording(path: &str) -> bool {
    let p = path.replace('\\', "/");
    let pat = patterns();
    if pat.system.is_match(&p) {
        return false;
    }
    if pat.voice.is_match(&p) {
        return true;
    }
    pat.user.is_match(&p) && !pat.music.is_match(&p)
}

fn is_audio(mime: Option<&str>, path: &str) -> bool {
    match mime {
        Some(m) if m.starts_with("audio/") || m == "application/ogg" => true,
        Some(m) if m.starts_with("video/") => false,
        _ => AUDIO_EXT.contains(&ext_of(path).as_str()),
    }
}

/// Progress of a run.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// `transcribe` or `translate`.
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub current: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub ok: u64,
    pub empty: u64,
    pub same: u64,
    pub failed: u64,
    pub unsupported: u64,
    /// Present from an earlier run.
    pub kept: u64,
    /// Medium not available (no media store, image not attached).
    pub missing: u64,
    /// Out of scope or too long.
    pub skipped: u64,
    /// Bytes read did not hash to the medium's SHA-256 (damaged store or image): not
    /// transcribed, because the result is keyed by that hash.
    pub mismatch: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub transcripts: Counts,
    pub translations: Counts,
    pub audio_seconds: f64,
    pub elapsed_ms: i64,
    pub run_id: i64,
    pub transcriber: Option<J>,
    pub translator: Option<J>,
}

/// Bytes of a medium (SHA-256, path of its source file in the image if known).
pub type MediaReader<'a> = dyn Fn(&str, Option<&str>) -> Option<Vec<u8>> + 'a;

pub struct Options<'a> {
    /// Case file (read only).
    pub case: &'a Path,
    /// Sidecar that takes the results.
    pub sidecar: &'a Path,
    pub settings: &'a AiSettings,
    pub config_dir: Option<&'a Path>,
    pub author: &'a str,
    pub media: &'a MediaReader<'a>,
    /// Try failed items again.
    pub redo_failed: bool,
    /// Only transcription / only translation (`None` = what the settings say).
    pub only: Option<&'a str>,
}

/// Media reader for the media store of a case (folder or `case.media.zip`).
pub fn store_reader(case: &Path, max_bytes: u64) -> impl Fn(&str, Option<&str>) -> Option<Vec<u8>> {
    let store = flown6_case::store::MediaStore::for_case(case);
    move |sha: &str, _path: Option<&str>| store.locate(sha).and_then(|l| l.read(max_bytes))
}

/// Builds the transcriber of the settings (`None` if transcription is off).
pub fn transcriber(
    s: &AiSettings,
    config_dir: Option<&Path>,
) -> Result<Option<Box<dyn Transcriber>>> {
    let t = &s.transcription;
    Ok(match t.provider {
        Provider::Off => None,
        Provider::Endpoint => Some(Box::new(crate::remote::RemoteTranscriber::new(
            crate::remote::Transport::endpoint(&t.endpoint.base_url, t.endpoint.api_key.clone())?,
            &t.endpoint.model,
        )?)),
        Provider::Node => {
            let dir = config_dir.ok_or_else(|| AiError::Input("no configuration folder".into()))?;
            Some(Box::new(crate::remote::RemoteTranscriber::new(
                crate::remote::Transport::node(dir, &t.node)?,
                "",
            )?))
        }
        Provider::Local => {
            #[cfg(feature = "local")]
            {
                let models = s
                    .models_dir(config_dir)
                    .ok_or_else(|| AiError::Input("no models folder".into()))?;
                Some(Box::new(crate::local::LocalTranscriber::new(
                    &models,
                    &t.local_model,
                    &s.device,
                )?))
            }
            #[cfg(not(feature = "local"))]
            {
                return Err(AiError::Input(
                    "this build has no local engine; use a service or an AI node".into(),
                ));
            }
        }
    })
}

/// Builds the translator of the settings (`None` if translation is off).
pub fn translator(
    s: &AiSettings,
    config_dir: Option<&Path>,
) -> Result<Option<Box<dyn Translator>>> {
    let t = &s.translation;
    Ok(match t.provider {
        Provider::Off => None,
        Provider::Endpoint => {
            let tr = crate::remote::Transport::endpoint(
                &t.endpoint.base_url,
                t.endpoint.api_key.clone(),
            )?;
            match t.api {
                TranslateApi::Libretranslate => Some(Box::new(crate::remote::LibreTranslator::new(
                    tr,
                    &t.endpoint.model,
                )?) as Box<dyn Translator>),
                TranslateApi::OpenaiChat => Some(Box::new(crate::remote::LlmTranslator::new(
                    tr,
                    &t.endpoint.model,
                )?)),
            }
        }
        Provider::Node => {
            let dir = config_dir.ok_or_else(|| AiError::Input("no configuration folder".into()))?;
            Some(Box::new(crate::remote::LibreTranslator::new(
                crate::remote::Transport::node(dir, &t.node)?,
                "",
            )?))
        }
        Provider::Local => {
            #[cfg(feature = "local")]
            {
                let models = s
                    .models_dir(config_dir)
                    .ok_or_else(|| AiError::Input("no models folder".into()))?;
                Some(Box::new(crate::local::LocalTranslator::new(
                    &models,
                    &t.local_model,
                    &s.device,
                )?))
            }
            #[cfg(not(feature = "local"))]
            {
                return Err(AiError::Input(
                    "this build has no local engine; use a service or an AI node".into(),
                ));
            }
        }
    })
}

fn table_exists(c: &Connection, t: &str) -> bool {
    c.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [t],
        |_| Ok(()),
    )
    .is_ok()
}

/// An audio medium to transcribe.
#[derive(Debug, Clone)]
pub struct AudioCandidate {
    pub sha256: String,
    pub mime: Option<String>,
    pub size: i64,
    pub path: Option<String>,
    pub chat: bool,
}

/// Audio media of the case in scope, each SHA-256 once, chat attachments first.
pub fn audio_candidates(c: &Connection, scope: Scope) -> Result<Vec<AudioCandidate>> {
    let mut out: Vec<AudioCandidate> = vec![];
    let mut seen = std::collections::HashSet::new();
    let audio_where = "(m.mime LIKE 'audio/%' OR m.mime = 'application/ogg' OR m.mime IS NULL \
         OR m.mime = 'application/octet-stream')";
    if table_exists(c, "thread_messages") {
        let mut st = c.prepare(&format!(
            "SELECT DISTINCT m.sha256, m.mime, m.size, sf.path FROM thread_messages tm \
             JOIN artifact_media am ON am.artifact_id = tm.artifact_id \
             JOIN media m ON m.sha256 = am.media_sha256 \
             LEFT JOIN source_files sf ON sf.id = m.source_file_id WHERE {audio_where}"
        ))?;
        let rows = st.query_map([], |r| {
            Ok(AudioCandidate {
                sha256: r.get(0)?,
                mime: r.get(1)?,
                size: r.get(2)?,
                path: r.get(3)?,
                chat: true,
            })
        })?;
        for r in rows {
            let a = r?;
            if is_audio(a.mime.as_deref(), a.path.as_deref().unwrap_or(""))
                && seen.insert(a.sha256.clone())
            {
                out.push(a);
            }
        }
    }
    let mut st = c.prepare(&format!(
        "SELECT m.sha256, m.mime, m.size, sf.path FROM media m \
         LEFT JOIN source_files sf ON sf.id = m.source_file_id WHERE {audio_where}"
    ))?;
    let rows = st.query_map([], |r| {
        Ok(AudioCandidate {
            sha256: r.get(0)?,
            mime: r.get(1)?,
            size: r.get(2)?,
            path: r.get(3)?,
            chat: false,
        })
    })?;
    for r in rows {
        let a = r?;
        let path = a.path.clone().unwrap_or_default();
        if !is_audio(a.mime.as_deref(), &path) || seen.contains(&a.sha256) {
            continue;
        }
        let take = match scope {
            Scope::All => true,
            Scope::Voice => is_voice_recording(&path),
        };
        if take {
            seen.insert(a.sha256.clone());
            out.push(a);
        }
    }
    Ok(out)
}

/// Chat descriptions of the case with their text field (`views.chat.body`).
fn chat_bodies(c: &Connection) -> Result<Vec<(String, String)>> {
    let mut out = vec![];
    let mut st = c.prepare("SELECT id, yaml FROM descriptions ORDER BY id")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for r in rows {
        let (id, yaml) = r?;
        if let Ok(d) = flown6_catalog::parse_yaml(&yaml)
            && let Some(chat) = d.views.as_ref().and_then(|v| v.chat.as_ref())
        {
            out.push((id, chat.body.clone()));
        }
    }
    Ok(out)
}

fn file_name(a: &AudioCandidate) -> String {
    let from_path = a
        .path
        .as_deref()
        .and_then(|p| p.rsplit(['/', '\\']).next())
        .filter(|n| !n.is_empty() && n.contains('.'))
        .map(str::to_string);
    from_path.unwrap_or_else(|| {
        let ext = match a.mime.as_deref().unwrap_or("") {
            "audio/ogg" | "application/ogg" => "ogg",
            "audio/opus" => "opus",
            "audio/amr" => "amr",
            "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
            "audio/mpeg" => "mp3",
            "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
            "audio/x-caf" => "caf",
            "audio/aac" => "aac",
            "audio/3gpp" => "3gp",
            _ => "bin",
        };
        format!("{}.{ext}", &a.sha256[..12.min(a.sha256.len())])
    })
}

/// Cloud hosts of the enrichment that this case (its sidecar) has not approved (ADR 0071
/// addendum 2026-11-26: consent per case, like agent search, ADR 0045). Local services and AI
/// nodes in the own network need none.
pub fn case_missing_consent(sidecar: &Path, s: &AiSettings) -> Result<Vec<String>> {
    let hosts = s.enrich_cloud_hosts();
    if hosts.is_empty() {
        return Ok(hosts);
    }
    let notes = flown6_case::notes::Notes::open_unbound(sidecar)?;
    let mut out = Vec::new();
    for h in hosts {
        if notes.ai_consent(&h)?.is_none() {
            out.push(h);
        }
    }
    Ok(out)
}

/// Grants the consent of this case for the enrichment's cloud hosts (the explicit act of the
/// person who starts the run: checkbox in Processing, `flowN6 enrich --approve-cloud`). Logged as
/// `ai.consent`. Returns the hosts granted now.
pub fn grant_case_consent(sidecar: &Path, s: &AiSettings, author: &str) -> Result<Vec<String>> {
    let missing = case_missing_consent(sidecar, s)?;
    if missing.is_empty() {
        return Ok(missing);
    }
    let notes = flown6_case::notes::Notes::open_unbound(sidecar)?;
    for h in &missing {
        notes.set_ai_consent(h, true, author)?;
    }
    Ok(missing)
}

/// Consecutive service errors after which the run stops (service down, key wrong).
const MAX_SERVICE_ERRORS: u32 = 5;

/// Runs the enrichment. `progress` gets the state, `log` lines for the run log.
pub fn run(
    o: &Options<'_>,
    progress: &mut dyn FnMut(&Progress),
    log: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> Result<Summary> {
    let started = crate::now_ms();
    let s = o.settings;
    if !s.enabled {
        return Err(AiError::Input(
            "AI enrichment is switched off in the settings".into(),
        ));
    }
    let missing = s.enrich_missing_consent();
    if !missing.is_empty() {
        return Err(AiError::Input(format!(
            "sending case data to {} has not been approved (AI settings)",
            missing.join(", ")
        )));
    }
    // A mistyped value would otherwise silently do nothing.
    if let Some(x) = o.only
        && !matches!(x, "transcribe" | "translate")
    {
        return Err(AiError::Input(format!(
            "unknown task `{x}` (transcribe or translate)"
        )));
    }
    // A cloud service also needs the consent of this case (ADR 0071 addendum 2026-11-26).
    let missing = case_missing_consent(o.sidecar, s)?;
    if !missing.is_empty() {
        return Err(AiError::Input(format!(
            "sending the content of this case to {} has not been approved for this case",
            missing.join(", ")
        )));
    }
    let do_transcribe =
        o.only.is_none_or(|x| x == "transcribe") && s.transcription.provider != Provider::Off;
    let do_translate =
        o.only.is_none_or(|x| x == "translate") && s.translation.provider != Provider::Off;
    let c = flown6_case::open_read_only_with(o.case, true)?;
    let store = EnrichStore::open(o.sidecar)?;
    // Settings without keys plus the program version: the plausibility checks and segmentation
    // are part of the result, so the run names the software that produced it.
    let mut run_settings = s.public();
    run_settings["program"] = json!(format!("flown6-ai {}", env!("CARGO_PKG_VERSION")));
    let run_id = store.start_run(o.author, &run_settings)?;
    {
        let notes = flown6_case::notes::Notes::open_unbound(o.sidecar)?;
        let hosts = s.cloud_hosts();
        notes.log(
            o.author,
            "ai.enrich",
            None,
            Some(&format!(
                "run {run_id}: transcription {:?}, translation {:?} → {}{}",
                s.transcription.provider,
                s.translation.provider,
                s.translation.target,
                if hosts.is_empty() {
                    String::new()
                } else {
                    format!("; cloud: {}", hosts.join(", "))
                }
            )),
        )?;
    }
    let mut sum = Summary {
        run_id,
        ..Default::default()
    };
    let result = (|| -> Result<()> {
        if do_transcribe {
            transcribe_all(o, &c, &store, run_id, &mut sum, progress, log, cancel)?;
        }
        if do_translate {
            translate_all(o, &c, &store, run_id, &mut sum, progress, log, cancel)?;
        }
        Ok(())
    })();
    sum.elapsed_ms = crate::now_ms() - started;
    let status = match &result {
        Ok(()) => "done",
        Err(AiError::Cancelled) => "cancelled",
        Err(_) => "failed",
    };
    let mut summary = serde_json::to_value(&sum).unwrap_or(J::Null);
    if let Err(e) = &result {
        summary["error"] = json!(e.to_string());
    }
    store.finish_run(run_id, status, &summary)?;
    result.map(|_| sum)
}

/// Do `bytes` hash to the medium's SHA-256 (hex, any case)?
fn is_medium(bytes: &[u8], sha256: &str) -> bool {
    crate::sha256_hex(bytes).eq_ignore_ascii_case(sha256)
}

/// "Not decodable" only because ffmpeg was missing, and it is there now: try again (the
/// format is not the problem, the machine was).
fn missing_decoder_now_present(error: Option<&str>) -> bool {
    error.is_some_and(|e| e.starts_with("ffmpeg not found")) && crate::audio::ffmpeg().is_some()
}

#[allow(clippy::too_many_arguments)]
fn transcribe_all(
    o: &Options<'_>,
    c: &Connection,
    store: &EnrichStore,
    run_id: i64,
    sum: &mut Summary,
    progress: &mut dyn FnMut(&Progress),
    log: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> Result<()> {
    let s = o.settings;
    let cands = audio_candidates(c, s.transcription.scope)?;
    log(&format!(
        "Transcription: {} recordings in scope",
        cands.len()
    ));
    let mut tr: Option<Box<dyn Transcriber>> = None;
    let language = Some(s.transcription.language.as_str()).filter(|l| !l.is_empty());
    // Size limit as a stand-in for the length before decoding: 16 kB/s (128 kbit/s).
    let max_bytes = (s.transcription.max_minutes.max(1) as i64) * 60 * 16_000;
    let mut errors = 0u32;
    let total = cands.len() as u64;
    for (i, a) in cands.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(AiError::Cancelled);
        }
        progress(&Progress {
            phase: "transcribe".into(),
            done: i as u64,
            total,
            current: a.path.clone().unwrap_or_else(|| a.sha256.clone()),
        });
        if let Some((st, err)) = store.transcript_state(&a.sha256)?
            && !(o.redo_failed && st == "failed")
            && !(st == "unsupported" && missing_decoder_now_present(err.as_deref()))
        {
            sum.transcripts.kept += 1;
            continue;
        }
        if a.size > max_bytes
            && !a
                .path
                .as_deref()
                .is_some_and(|p| ext_of(p) == "opus" || ext_of(p) == "amr")
        {
            sum.transcripts.skipped += 1;
            continue;
        }
        let Some(bytes) = (o.media)(&a.sha256, a.path.as_deref()) else {
            sum.transcripts.missing += 1;
            continue;
        };
        // The transcript is stored under the medium's SHA-256 and shown for every record that
        // references it: transcribe only bytes that are provably that medium.
        if !is_medium(&bytes, &a.sha256) {
            sum.transcripts.mismatch += 1;
            log(&format!(
                "Transcription of {}: bytes read do not match SHA-256 {}; skipped",
                file_name(a),
                a.sha256
            ));
            continue;
        }
        if tr.is_none() {
            tr = transcriber(s, o.config_dir)?;
            if let Some(t) = &tr {
                sum.transcriber = Some(serde_json::to_value(t.provenance()).unwrap_or(J::Null));
            }
        }
        let Some(t) = tr.as_mut() else {
            return Ok(());
        };
        let name = file_name(a);
        let input = AudioInput {
            bytes: &bytes,
            filename: &name,
            mime: a.mime.as_deref(),
        };
        let mut row = Transcript {
            sha256: a.sha256.clone(),
            created_ms: crate::now_ms(),
            ..Default::default()
        };
        match t.transcribe(&input, language) {
            Ok(raw) => {
                errors = 0;
                let mut segs = raw.segments.clone();
                let flags = quality::check(&mut segs);
                let text = quality::text(&segs);
                sum.audio_seconds += raw.duration_s.unwrap_or(0.0);
                if raw
                    .duration_s
                    .is_some_and(|d| d > s.transcription.max_minutes.max(1) as f64 * 60.0 + 30.0)
                {
                    row.flags.push("longer-than-limit".into());
                }
                row.status = if text.is_empty() { "empty" } else { "ok" }.into();
                if row.status == "ok" {
                    sum.transcripts.ok += 1;
                } else {
                    sum.transcripts.empty += 1;
                }
                row.language = raw.language.clone();
                row.language_prob = raw.language_prob;
                row.text = (!text.is_empty()).then_some(text);
                row.segments = segs;
                row.duration_s = raw.duration_s;
                row.flags.extend(flags);
                row.provenance = t.provenance();
                if let Some(m) = raw.model_sha256 {
                    row.provenance.model_sha256 = Some(m);
                }
                if !raw.model.is_empty() {
                    row.provenance.model = raw.model;
                }
            }
            Err(AiError::Audio(e)) => {
                row.status = "unsupported".into();
                row.error = Some(e);
                row.provenance = t.provenance();
                sum.transcripts.unsupported += 1;
            }
            Err(AiError::Cancelled) => return Err(AiError::Cancelled),
            Err(e) => {
                errors += 1;
                log(&format!("Transcription of {name} failed: {e}"));
                row.status = "failed".into();
                row.error = Some(e.to_string());
                row.provenance = t.provenance();
                sum.transcripts.failed += 1;
                if errors >= MAX_SERVICE_ERRORS {
                    store.put_transcript(&row, Some(run_id))?;
                    return Err(AiError::Service(format!(
                        "{MAX_SERVICE_ERRORS} transcriptions in a row failed; stopped ({e})"
                    )));
                }
            }
        }
        store.put_transcript(&row, Some(run_id))?;
    }
    progress(&Progress {
        phase: "transcribe".into(),
        done: total,
        total,
        current: String::new(),
    });
    log(&format!(
        "Transcription: {} with text, {} without speech, {} kept, {} failed, {} not decodable, {} media missing, {} hash mismatch, {} skipped",
        sum.transcripts.ok,
        sum.transcripts.empty,
        sum.transcripts.kept,
        sum.transcripts.failed,
        sum.transcripts.unsupported,
        sum.transcripts.missing,
        sum.transcripts.mismatch,
        sum.transcripts.skipped
    ));
    Ok(())
}

/// Translator state of a run: sends the queue in batches and stores the results.
struct Tx<'a, 'b> {
    o: &'a Options<'b>,
    store: &'a EnrichStore,
    run_id: i64,
    target: String,
    tr: Option<Box<dyn Translator>>,
    errors: u32,
}

impl Tx<'_, '_> {
    fn flush(
        &mut self,
        queue: &mut Vec<Pending>,
        sum: &mut Summary,
        log: &mut dyn FnMut(&str),
        force: bool,
    ) -> Result<()> {
        if queue.is_empty() {
            return Ok(());
        }
        if self.tr.is_none() {
            self.tr = translator(self.o.settings, self.o.config_dir)?;
            if let Some(t) = self.tr.as_ref() {
                sum.translator = Some(serde_json::to_value(t.provenance()).unwrap_or(J::Null));
            }
        }
        let target = self.target.clone();
        let Some(t) = self.tr.as_mut() else {
            queue.clear();
            return Ok(());
        };
        let batch = t.batch().max(1);
        if !force && queue.len() < batch {
            return Ok(());
        }
        let items: Vec<TextItem> = queue
            .iter()
            .map(|p| TextItem {
                text: p.text.clone(),
                source: p.source.clone(),
            })
            .collect();
        let mut results: Vec<std::result::Result<crate::TranslatedText, String>> = vec![];
        match t.translate(&items, &target) {
            Ok(v) if v.len() == items.len() => {
                self.errors = 0;
                results.extend(v.into_iter().map(Ok));
            }
            // A batch failed: one by one, so one bad text does not take the others with it.
            other if items.len() > 1 => {
                if let Err(e) = other {
                    log(&format!(
                        "Translation of {} texts failed ({e}); one by one",
                        items.len()
                    ));
                }
                for it in &items {
                    results.push(
                        t.translate(std::slice::from_ref(it), &target)
                            .map_err(|e| e.to_string())
                            .and_then(|mut v| v.pop().ok_or_else(|| "no answer".to_string())),
                    );
                }
            }
            Ok(_) => results.push(Err("no answer".into())),
            Err(e) => results.push(Err(e.to_string())),
        }
        let prov = t.provenance();
        for (p, r) in queue.drain(..).zip(results) {
            let mut row = Translation {
                text_sha256: p.sha.clone(),
                target: target.clone(),
                kind: p.kind.into(),
                source_lang: p.detected.clone(),
                detector: p.conf.map(|_| crate::langid::DETECTOR.into()),
                detector_conf: p.conf,
                original: p.text.clone(),
                provenance: prov.clone(),
                created_ms: crate::now_ms(),
                ..Default::default()
            };
            match r {
                Ok(t) => {
                    let same = t.text.trim() == p.text.trim();
                    row.status = if same { "same" } else { "ok" }.into();
                    if t.source.is_some() {
                        row.source_lang = t.source;
                    }
                    row.translated = Some(t.text);
                    if same {
                        sum.translations.same += 1;
                    } else {
                        sum.translations.ok += 1;
                    }
                }
                Err(e) => {
                    row.status = "failed".into();
                    row.error = Some(e);
                    sum.translations.failed += 1;
                    self.errors += 1;
                }
            }
            self.store.put_translation(&row, Some(self.run_id))?;
        }
        if self.errors >= MAX_SERVICE_ERRORS {
            return Err(AiError::Service(format!(
                "{MAX_SERVICE_ERRORS} translations in a row failed; stopped"
            )));
        }
        Ok(())
    }
}

/// A text waiting for its translation.
struct Pending {
    sha: String,
    text: String,
    /// Source language for the service (only if detected reliably).
    source: Option<String>,
    /// Detected language (also unreliable), for the record.
    detected: Option<String>,
    conf: Option<f64>,
    kind: &'static str,
}

/// Decides whether a text is translated: language differs from the target, not too short.
fn needs_translation(
    text: &str,
    target: &str,
    min_chars: u32,
) -> Option<(Option<String>, Option<String>, Option<f64>)> {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    if letters < min_chars.max(1) as usize {
        return None;
    }
    match crate::langid::detect(text) {
        Some(d) if d.lang == target => None,
        // Unreliable and short: only translate if the script is clearly not the target's.
        Some(d) => Some((
            d.reliable.then(|| d.lang.clone()),
            Some(d.lang),
            Some(d.confidence),
        )),
        None => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn translate_all(
    o: &Options<'_>,
    c: &Connection,
    store: &EnrichStore,
    run_id: i64,
    sum: &mut Summary,
    progress: &mut dyn FnMut(&Progress),
    log: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> Result<()> {
    let s = o.settings;
    let target = s.translation.target.clone();
    let mut tx = Tx {
        o,
        store,
        run_id,
        target: target.clone(),
        tr: None,
        errors: 0,
    };
    let mut queue: Vec<Pending> = vec![];
    let mut queued = std::collections::HashSet::new();

    // 1. Transcripts.
    if s.translation.transcripts {
        let mut st = store.conn().prepare(
            "SELECT text_sha256, text, language FROM ai_transcripts WHERE status = 'ok' AND text IS NOT NULL",
        )?;
        let rows: Vec<(String, String, Option<String>)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        log(&format!("Translation: {} transcripts", rows.len()));
        for (i, (sha, text, lang)) in rows.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(AiError::Cancelled);
            }
            if lang.as_deref() == Some(target.as_str()) {
                sum.translations.same += 1;
                continue;
            }
            if let Some(st) = store.translation_status(&sha, &target)?
                && !(o.redo_failed && st == "failed")
            {
                sum.translations.kept += 1;
                continue;
            }
            if !queued.insert(sha.clone()) {
                continue;
            }
            progress(&Progress {
                phase: "translate".into(),
                done: i as u64,
                total: 0,
                current: String::new(),
            });
            queue.push(Pending {
                sha,
                text,
                source: lang.clone(),
                detected: lang,
                conf: None,
                kind: "transcript",
            });
            tx.flush(&mut queue, sum, log, false)?;
        }
        tx.flush(&mut queue, sum, log, true)?;
    }

    // 2. Chat messages.
    if s.translation.messages && table_exists(c, "thread_messages") {
        let total: u64 = c
            .query_row("SELECT count(*) FROM thread_messages", [], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .unwrap_or(0) as u64;
        log(&format!("Translation: {total} chat messages to check"));
        let mut done = 0u64;
        let mut refs: Vec<(String, String, String)> = vec![];
        for (desc, body) in chat_bodies(c)? {
            let path = format!("$.\"{}\"", body.replace('"', "\\\""));
            let mut st = c.prepare(
                "SELECT a.record_key, CAST(json_extract(a.data, ?2) AS TEXT) FROM artifacts a \
                 JOIN thread_messages tm ON tm.artifact_id = a.id WHERE a.description_id = ?1",
            )?;
            let mut rows = st.query(rusqlite::params![desc, path])?;
            while let Some(r) = rows.next()? {
                done += 1;
                if done.is_multiple_of(500) {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(AiError::Cancelled);
                    }
                    progress(&Progress {
                        phase: "translate".into(),
                        done,
                        total,
                        current: desc.clone(),
                    });
                    store.put_refs(&refs)?;
                    refs.clear();
                }
                let key: Option<String> = r.get(0)?;
                let text: Option<String> = r.get(1)?;
                let (Some(key), Some(text)) = (key, text) else {
                    continue;
                };
                let text = text.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let sha = text_sha256(&text);
                if queued.contains(&sha) {
                    refs.push((key, body.clone(), sha));
                    continue;
                }
                match store.translation_status(&sha, &target)? {
                    Some(st) if !(o.redo_failed && st == "failed") => {
                        sum.translations.kept += 1;
                        refs.push((key, body.clone(), sha));
                        continue;
                    }
                    _ => {}
                }
                let Some((source, detected, conf)) =
                    needs_translation(&text, &target, s.translation.min_chars)
                else {
                    sum.translations.skipped += 1;
                    continue;
                };
                queued.insert(sha.clone());
                refs.push((key, body.clone(), sha.clone()));
                queue.push(Pending {
                    sha,
                    text,
                    source,
                    detected,
                    conf,
                    kind: "message",
                });
                tx.flush(&mut queue, sum, log, false)?;
            }
        }
        tx.flush(&mut queue, sum, log, true)?;
        store.put_refs(&refs)?;
        progress(&Progress {
            phase: "translate".into(),
            done: total,
            total,
            current: String::new(),
        });
    }
    log(&format!(
        "Translation: {} translated, {} already in the target language, {} kept, {} failed, {} not needed",
        sum.translations.ok,
        sum.translations.same,
        sum.translations.kept,
        sum.translations.failed,
        sum.translations.skipped
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_bytes_of_the_medium_are_transcribed() {
        let sha = crate::sha256_hex(b"voice");
        assert!(is_medium(b"voice", &sha));
        assert!(is_medium(b"voice", &sha.to_ascii_uppercase()));
        assert!(!is_medium(b"voic", &sha));
        assert!(!is_medium(b"voice", ""));
    }

    #[test]
    fn system_voice_assets_are_not_recordings() {
        assert!(!super::is_voice_recording(
            "filesystem1/private/var/MobileAsset/AssetsV2/com_apple_MobileAsset_TTSAXResourceModelAssets/x/AssetData/sample.caf"
        ));
        assert!(!super::is_voice_recording(
            "Dump/system/media/audio/ui/Effect_Tick.ogg"
        ));
        assert!(!super::is_voice_recording(
            "filesystem1/Library/Audio/Tunings/Generic/Haptics/AudioResources/KeyClick.caf"
        ));
        assert!(super::is_voice_recording(
            "filesystem1/private/var/mobile/Library/Recordings/20260101 120000.m4a"
        ));
    }

    use super::*;

    #[test]
    fn recognises_voice_recordings() {
        for p in [
            "/data/media/0/WhatsApp/Media/WhatsApp Voice Notes/202301/PTT-20230101-WA0001.opus",
            "/private/var/mobile/Media/Recordings/20230101 101010.m4a",
            "/Users/a/Downloads/Sprachnachricht von Max.ogg",
            "/data/media/0/Recordings/Call recordings/call_123.m4a",
        ] {
            assert!(is_voice_recording(p), "{p}");
        }
        for p in [
            "/System/Library/Audio/UISounds/key_press.caf",
            "/data/media/0/Music/song.mp3",
            "/Applications/GarageBand.app/Contents/loop.caf",
            "/data/app/x/res/raw/notification.ogg",
            "/Users/a/Music/iTunes/x.m4a",
        ] {
            assert!(!is_voice_recording(p), "{p}");
        }
    }

    #[test]
    fn translation_needed_only_for_foreign_text() {
        assert!(needs_translation("Wir treffen uns morgen am Bahnhof um acht.", "de", 4).is_none());
        assert!(
            needs_translation("Встретимся завтра утром на вокзале в восемь.", "de", 4).is_some()
        );
        assert!(needs_translation("ok", "de", 4).is_none());
        assert!(needs_translation("👍👍", "de", 4).is_none());
    }
}
