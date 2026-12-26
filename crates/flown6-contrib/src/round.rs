//! Analysis round in a case (ADR 0060): `<case>/contrib/<n>/` is also the staging folder of the
//! analysis (one round = one package) and holds `round.json`. After the check passes, the
//! description file goes into the local catalog, and the supplement source `<exhibit>-E<n>` attaches
//! the new records to the case. Device verification then decides about sharing.

use crate::{ContribError, Result};
use flown6_case::fall::{self, Fall};
use flown6_catalog::local::{self, LocalCatalog};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Folder of the rounds in the case.
pub const DIR: &str = "contrib";
pub const FILE: &str = "round.json";
const LOCK: &str = "round.lock";
const FORMAT: &str = "flown6-contrib-round/1";

/// Status of a round.
pub mod status {
    /// Local catalog and supplement source are in place; verification is pending.
    pub const PENDING: &str = "pending";
    pub const VERIFIED: &str = "verified";
    pub const DEVIATION: &str = "deviation";
    pub const NOT_POSSIBLE: &str = "not_possible";
    /// Discarded ("Cancel" or replaced by a new round).
    pub const REJECTED: &str = "rejected";
    pub const SHARED: &str = "shared";
    /// Check of the description file not passed; no supplement source.
    pub const FAILED: &str = "failed";
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DescRef {
    pub id: String,
    pub version: u32,
    pub sha256: String,
}

/// What device verification found (numbers, no contents).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerificationSummary {
    pub session: Option<String>,
    pub ok: u32,
    pub deviation: u32,
    pub not_checkable: u32,
    /// Kinds of deviations (`time`, `sender` …) with description ID and field, without values.
    #[serde(default)]
    pub deviations: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Result of the check with the ground truth from the device (`matched`, `entries`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ground_truth: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RoundFile {
    pub format: String,
    pub round: u32,
    /// Exhibit whose image was read.
    pub exhibit: String,
    #[serde(default)]
    pub package: String,
    /// Identifier of the supplement source in the case, once it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplement: Option<String>,
    #[serde(default)]
    pub descriptions: Vec<DescRef>,
    pub status: String,
    #[serde(default)]
    pub attempts: u32,
    /// Round this one replaces (new analysis round after a deviation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<u32>,
    /// Feedback from the verification of the previous round (context for the agent).
    #[serde(default)]
    pub feedback: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationSummary>,
    /// Created automatically (`--auto`).
    #[serde(default)]
    pub auto: bool,
    /// Image that was read, if it is not where the case records it (image moved, case passed on
    /// without it). `round apply` reads the same one again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// Events (time, text) for traceability.
    #[serde(default)]
    pub log: Vec<(i64, String)>,
}

#[derive(Debug, Clone)]
pub struct Round {
    pub dir: PathBuf,
    pub file: RoundFile,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Target of an analysis: a case (made from a single case file if needed) and an exhibit.
pub struct CaseTarget {
    pub fall: Fall,
    pub exhibit: String,
    pub image: PathBuf,
    /// `image` was given by the user instead of taken from the case.
    pub image_given: bool,
    /// The case file was turned into a case for this (`<name>.fall/`).
    pub wrapped: bool,
}

/// Resolves `--case`: case folder, `fall.json` or a single case file (becomes a case, ADR 0060).
pub fn resolve_case(path: &Path, exhibit: Option<&str>, author: &str) -> Result<CaseTarget> {
    resolve_case_with(path, exhibit, author, None)
}

/// Like [`resolve_case`], with the image given by the user (`--image` next to `--case`): for a case
/// whose image is no longer where the case records it, or that was passed on without its image.
/// That it is the exhibit's image is the user's statement; the case itself is not changed.
pub fn resolve_case_with(
    path: &Path,
    exhibit: Option<&str>,
    author: &str,
    image: Option<&Path>,
) -> Result<CaseTarget> {
    let case_err = |e: flown6_case::CaseError| ContribError::Input(e.to_string());
    let (fall, wrapped) = if fall::is_fall(path) {
        (Fall::open(path).map_err(case_err)?, false)
    } else if path.is_file() {
        let wrap = fall::wrap_dir(path);
        let existed = fall::is_fall(&wrap);
        (Fall::wrap_case(path, author).map_err(case_err)?, !existed)
    } else {
        return Err(ContribError::Input(format!(
            "{}: neither a case nor a case file",
            path.display()
        )));
    };
    let candidates: Vec<&fall::Exhibit> = fall
        .manifest
        .exhibits
        .iter()
        .filter(|e| e.supplement.is_none())
        .collect();
    let ex = match exhibit {
        Some(id) => candidates
            .iter()
            .find(|e| e.id == id)
            .copied()
            .ok_or_else(|| {
                ContribError::Input(format!("Exhibit “{id}” does not exist in the case"))
            })?,
        None => match candidates.as_slice() {
            [one] => *one,
            [] => return Err(ContribError::Input("The case has no exhibits".into())),
            many => {
                return Err(ContribError::Input(format!(
                    "The case has several exhibits ({}); please pass --exhibit",
                    many.iter()
                        .map(|e| e.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        },
    };
    let image_given = image.is_some();
    let image = match image {
        Some(i) if i.exists() => i.to_path_buf(),
        Some(i) => {
            return Err(ContribError::Input(format!(
                "Image not found: {}",
                i.display()
            )));
        }
        None => {
            let image = fall.image_path(ex).ok_or_else(|| {
                ContribError::Input(format!(
                    "No image is recorded for exhibit “{}”; pass the image with --image",
                    ex.id
                ))
            })?;
            if !image.exists() {
                return Err(ContribError::Input(format!(
                    "Image of exhibit “{}” not found: {} – pass its current location with --image",
                    ex.id,
                    image.display()
                )));
            }
            image
        }
    };
    Ok(CaseTarget {
        exhibit: ex.id.clone(),
        image,
        image_given,
        fall,
        wrapped,
    })
}

pub fn rounds_dir(fall: &Fall) -> PathBuf {
    fall.dir.join(DIR)
}

/// All rounds of the case, by number.
pub fn list(fall: &Fall) -> Vec<Round> {
    let mut v: Vec<Round> = std::fs::read_dir(rounds_dir(fall))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Round::open(&e.path()).ok())
        .collect();
    v.sort_by_key(|r| r.file.round);
    v
}

impl Round {
    pub fn open(dir: &Path) -> Result<Round> {
        let text = std::fs::read(dir.join(FILE))?;
        let file: RoundFile = serde_json::from_slice(&text)
            .map_err(|e| ContribError::Input(format!("{}: {e}", dir.join(FILE).display())))?;
        if file.format != FORMAT {
            return Err(ContribError::Input(format!(
                "{}: unknown format",
                dir.display()
            )));
        }
        Ok(Round {
            dir: dir.to_path_buf(),
            file,
        })
    }

    /// Round `n` of the case.
    pub fn by_number(fall: &Fall, n: u32) -> Result<Round> {
        let dir = rounds_dir(fall).join(n.to_string());
        if !dir.join(FILE).is_file() {
            return Err(ContribError::Input(format!(
                "The case has no analysis round {n} (`flowN6 round list` lists them)"
            )));
        }
        Round::open(&dir)
    }

    /// Creates the next round (`contrib/<n>/`).
    pub fn create(fall: &Fall, exhibit: &str, auto: bool, previous: Option<u32>) -> Result<Round> {
        let base = rounds_dir(fall);
        std::fs::create_dir_all(&base)?;
        let mut n = list(fall).iter().map(|r| r.file.round).max().unwrap_or(0) + 1;
        // Folders without round.json count too (aborted creation). `create_dir` (not `_all`)
        // claims the number: two analyses started at the same time get different rounds.
        let dir = loop {
            let dir = base.join(n.to_string());
            match std::fs::create_dir(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => return Err(e.into()),
            }
        };
        let now = now_ms();
        let r = Round {
            dir,
            file: RoundFile {
                format: FORMAT.into(),
                round: n,
                exhibit: exhibit.into(),
                package: String::new(),
                supplement: None,
                descriptions: vec![],
                status: status::FAILED.into(),
                attempts: 0,
                previous,
                feedback: vec![],
                verification: None,
                auto,
                image: None,
                created_ms: now,
                updated_ms: now,
                log: vec![(now, "Round created".into())],
            },
        };
        r.save()?;
        Ok(r)
    }

    pub fn save(&self) -> Result<()> {
        let text = serde_json::to_vec_pretty(&self.file)
            .map_err(|e| ContribError::Internal(e.to_string()))?;
        let tmp = self.dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, self.dir.join(FILE))?;
        Ok(())
    }

    /// Held while an analysis works on the round, so that [`finish_interrupted`] can tell a running
    /// one from an interrupted one; the system releases it when the process ends in any way.
    /// `None`: another process holds it.
    pub fn lock(&self) -> Result<Option<std::fs::File>> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(LOCK))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    pub fn note(&mut self, text: &str) {
        let now = now_ms();
        self.file.updated_ms = now;
        self.file.log.push((now, text.into()));
    }

    pub fn set_status(&mut self, s: &str, why: &str) {
        self.file.status = s.into();
        self.note(&format!("Status {s}: {why}"));
    }

    /// Description files of the round (staging folder = round folder).
    pub fn staged(&self) -> Result<Vec<DescRef>> {
        let st = crate::staging::Staging::open(&self.dir)?;
        let mut v = Vec::new();
        for f in st.descriptions() {
            let l = flown6_catalog::load_file(&f)
                .map_err(|e| ContribError::Input(format!("{}: {e}", f.display())))?;
            v.push(DescRef {
                id: l.desc.id.clone(),
                version: l.desc.version,
                sha256: l.sha256.clone(),
            });
        }
        Ok(v)
    }
}

/// Enters the round's descriptions into the local catalog.
pub fn register_local(config_dir: &Path, round: &Round, case_label: &str) -> Result<()> {
    let mut lc = LocalCatalog::load(config_dir).map_err(|e| ContribError::Input(e.to_string()))?;
    for d in &round.file.descriptions {
        lc.upsert(local::Entry {
            root: round.dir.clone(),
            id: d.id.clone(),
            version: d.version,
            sha256: d.sha256.clone(),
            status: local::status::PENDING.into(),
            case: Some(case_label.into()),
            added_ms: now_ms(),
        });
    }
    lc.save(config_dir)
        .map_err(|e| ContribError::Input(e.to_string()))
}

/// Sets the status in the local catalog; `None` removes the descriptions.
pub fn update_local(config_dir: &Path, round: &Round, st: Option<&str>) -> Result<()> {
    let mut lc = LocalCatalog::load(config_dir).map_err(|e| ContribError::Input(e.to_string()))?;
    for d in &round.file.descriptions {
        // Only entries of this round: a newer round with the same ID stays untouched.
        if lc.get(&d.id).is_some_and(|e| e.root == round.dir) {
            match st {
                Some(s) => {
                    lc.set_status(&d.id, s);
                }
                None => {
                    lc.remove(&d.id);
                }
            }
        }
    }
    lc.save(config_dir)
        .map_err(|e| ContribError::Input(e.to_string()))
}

/// Runs the round's descriptions against the exhibit's image and attaches the result to the case
/// as supplement source `<exhibit>-E<n>`. The existing case file stays unchanged.
pub fn build_supplement(
    target: &mut CaseTarget,
    round: &mut Round,
    catalog_root: &Path,
    author: &str,
    progress: &mut dyn FnMut(&str),
) -> Result<String> {
    let ids: Vec<String> = round
        .file
        .descriptions
        .iter()
        .map(|d| d.id.clone())
        .collect();
    if ids.is_empty() {
        return Err(ContribError::Input(
            "Round without description files".into(),
        ));
    }
    let mut catalog = flown6_catalog::Catalog::load(catalog_root)
        .map_err(|e| ContribError::Input(e.to_string()))?;
    let mut lc = LocalCatalog::default();
    for d in &round.file.descriptions {
        lc.upsert(local::Entry {
            root: round.dir.clone(),
            id: d.id.clone(),
            version: d.version,
            sha256: d.sha256.clone(),
            status: local::status::PENDING.into(),
            case: None,
            added_ms: 0,
        });
    }
    let m = local::with_local(&mut catalog, &lc);
    if let Some((_, e)) = m.errors.first() {
        return Err(ContribError::Input(e.clone()));
    }
    if !m.superseded.is_empty() {
        return Err(ContribError::Input(format!(
            "already in the official catalog: {} – process the image again with the current catalog",
            m.superseded.join(", ")
        )));
    }
    let catalog = catalog.filter(&ids);
    let id = fall::supplement_id(&round.file.exhibit, round.file.round);
    let out_dir = target.fall.exhibit_dir(&id);
    std::fs::create_dir_all(&out_dir)?;
    let out = out_dir.join("case.db");
    let image = flown6_image::open_image(&target.image)?;
    let opts = flown6_engine::RunOptions {
        image_label: target.image.display().to_string(),
        write_report: true,
        ..Default::default()
    };
    progress(&format!("Supplement source {id}: {} …", ids.join(", ")));
    let report = flown6_engine::run(&catalog, image.as_ref(), &out, &opts, progress)
        .map_err(|e| ContribError::Input(format!("Supplement source: {e}")))?;
    progress(&format!(
        "Supplement source {id}: {} records",
        report.totals.artifacts
    ));
    target
        .fall
        .add_supplement(&round.file.exhibit, round.file.round, &out, author)
        .map_err(|e| ContribError::Input(e.to_string()))?;
    target
        .fall
        .build_index(progress)
        .map_err(|e| ContribError::Input(format!("Case index: {e}")))?;
    round.file.supplement = Some(id.clone());
    round.note(&format!("Supplement source {id} attached"));
    round.save()?;
    Ok(id)
}

/// Takes a round whose description passed the check into the case: supplement source, status
/// `pending`, local catalog. Only a round that got through all of it may replace the previous one
/// ([`replace_previous`]), and nothing before the last step touches what belongs to the previous
/// one: the local catalog has one entry per description ID, which still points to the previous
/// round until then. On an error the round is `failed`, and its supplement source is detached.
pub fn accept(
    target: &mut CaseTarget,
    round: &mut Round,
    catalog_root: &Path,
    config_dir: Option<&Path>,
    author: &str,
    progress: &mut dyn FnMut(&str),
) -> Result<String> {
    let label = target.fall.manifest.name.clone();
    let done = build_supplement(target, round, catalog_root, author, progress).and_then(|id| {
        round.set_status(status::PENDING, "Check without ground truth passed");
        round.save()?;
        if let Some(c) = config_dir {
            register_local(c, round, &label)?;
        }
        Ok(id)
    });
    if let Err(e) = &done {
        round.set_status(status::FAILED, &format!("Supplement source: {e}"));
        round.save()?;
        // Attached, but the index or a later step failed: a failed round has no data in the case.
        detach_supplement(&mut target.fall, round, author, "round failed")?;
    }
    done
}

/// Discards the round that `round` replaces. Only for a round taken in by [`accept`].
pub fn replace_previous(
    fall: &mut Fall,
    round: &Round,
    config_dir: Option<&Path>,
    author: &str,
) -> Result<Option<u32>> {
    let Some(n) = round.file.previous else {
        return Ok(None);
    };
    let mut prev = Round::by_number(fall, n)?;
    if prev.file.status == status::REJECTED {
        return Ok(None);
    }
    let why = format!("replaced by round {}", round.file.round);
    reject(fall, &mut prev, config_dir, author, &why)?;
    Ok(Some(n))
}

/// Finishes what an interrupted analysis (crash, power loss) left half done: a failed round whose
/// supplement source is still attached loses it, and a round that was taken in replaces its
/// previous one. Rounds another process is working on ([`Round::lock`]) are left alone.
pub fn finish_interrupted(
    fall: &mut Fall,
    config_dir: Option<&Path>,
    author: &str,
) -> Result<Vec<String>> {
    let mut said = Vec::new();
    for round in list(fall) {
        let n = round.file.round;
        let Some(_lock) = round.lock()? else {
            continue;
        };
        // As it is now: the other process may have ended between the listing and the lock.
        let round = Round::by_number(fall, n)?;
        match round.file.status.as_str() {
            status::REJECTED => {}
            status::FAILED => {
                if detach_supplement(fall, &round, author, "round was interrupted")? {
                    said.push(format!(
                        "Round {n} was interrupted: its supplement source is detached"
                    ));
                }
            }
            _ => {
                let open = round.file.previous.is_some_and(|p| {
                    Round::by_number(fall, p).is_ok_and(|p| p.file.status != status::REJECTED)
                });
                if open {
                    if round.file.status == status::PENDING
                        && let Some(c) = config_dir
                    {
                        let label = fall.manifest.name.clone();
                        register_local(c, &round, &label)?;
                    }
                    if let Some(p) = replace_previous(fall, &round, config_dir, author)? {
                        said.push(format!("Round {p} discarded (replaced by round {n})"));
                    }
                }
            }
        }
    }
    Ok(said)
}

/// Detaches the round's supplement source from the case, if attached; its case file stays.
fn detach_supplement(fall: &mut Fall, round: &Round, author: &str, why: &str) -> Result<bool> {
    // By number, not from `round.json`: after an interruption it is not recorded there yet.
    let id = fall::supplement_id(&round.file.exhibit, round.file.round);
    if fall.exhibit(&id).is_none() {
        return Ok(false);
    }
    fall.remove_exhibit(&id, author)
        .map_err(|e| ContribError::Input(e.to_string()))?;
    // Not recorded is not done (ADR 0090 §3): a failed entry fails the rejection.
    let n = fall
        .notes()
        .map_err(|e| ContribError::Internal(e.to_string()))?;
    n.log(author, "contrib.supplement.reject", Some(&id), Some(why))
        .map_err(|e| ContribError::Internal(e.to_string()))?;
    fall.build_index(&mut |_| {})
        .map_err(|e| ContribError::Input(format!("Case index: {e}")))?;
    Ok(true)
}

/// Discards a round: detach the supplement source (the case file stays), remove local
/// descriptions, status `rejected`.
pub fn reject(
    fall: &mut Fall,
    round: &mut Round,
    config_dir: Option<&Path>,
    author: &str,
    why: &str,
) -> Result<()> {
    detach_supplement(fall, round, author, why)?;
    if let Some(c) = config_dir {
        update_local(c, round, None)?;
    }
    round.set_status(status::REJECTED, why);
    round.save()
}

/// Result of the verification as the viewer writes it to `private/verification.json`
/// (ADR 0060). `truth` holds the records confirmed on the device as ground-truth rows – real
/// values, hence under `private/`; after synthesis only the generated values are in the catalog.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationInput {
    /// `verified`, `deviation` or `not_possible`.
    pub outcome: String,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub ok: u32,
    #[serde(default)]
    pub deviation: u32,
    #[serde(default)]
    pub not_checkable: u32,
    #[serde(default)]
    pub deviations: Vec<serde_json::Value>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub truth: Vec<flown6_catalog::truth::TruthEntry>,
    /// Number of planned record checks of the session. Only this can prove "fewer than
    /// [`MIN_OK`] records, but all confirmed"; if missing, the minimum applies.
    #[serde(default)]
    pub planned: Option<u32>,
}

impl VerificationInput {
    /// Does the result meet the condition for "verified" (ADR 0060)? No deviation and
    /// at least [`MIN_OK`] confirmed records – all of them if fewer records were planned.
    /// A record is confirmed with `ok` and a ground-truth row (the viewer counts the same way).
    pub fn verified_gate(&self) -> std::result::Result<(), String> {
        if self.deviation > 0 {
            return Err(format!(
                "“verified” is not possible with {} deviation(s)",
                self.deviation
            ));
        }
        let confirmed = u32::try_from(self.truth.len())
            .unwrap_or(u32::MAX)
            .min(self.ok);
        if confirmed == 0 {
            return Err("“verified” needs confirmed records".into());
        }
        if confirmed >= MIN_OK || self.planned == Some(confirmed) {
            return Ok(());
        }
        Err(match self.planned {
            Some(p) => format!(
                "“verified” needs at least {MIN_OK} confirmed records (all of them if there are \
                 fewer): {confirmed} of {p} confirmed"
            ),
            None => format!(
                "“verified” needs at least {MIN_OK} confirmed records: only {confirmed} \
                 confirmed (and `planned` is missing as proof that there are no more)"
            ),
        })
    }
}

pub const VERIFICATION_FILE: &str = "verification.json";

/// Minimum number of confirmed records for "verified" (with fewer records: all).
pub const MIN_OK: u32 = 3;

/// Fixture files of the round as (package, app version, device path).
fn fixture_sources(st: &crate::staging::Staging) -> Vec<(String, String, String)> {
    let base = st.root.join("fixtures");
    let mut v = Vec::new();
    for f in crate::staging::walk(&base) {
        let Ok(rel) = f.strip_prefix(&base) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let mut parts = rel.splitn(3, '/');
        if let (Some(pk), Some(ver), Some(dev)) = (parts.next(), parts.next(), parts.next()) {
            v.push((pk.to_string(), ver.to_string(), dev.to_string()));
        }
    }
    v.sort();
    v
}

/// Evaluates the round's `private/verification.json`:
/// - `verified`: ground truth from the verification, synthesize the fixture again, full check;
///   passed → status `verified`, PR text, local catalog `verified`.
/// - `deviation`: status `deviation`, deviations as feedback for a new round.
/// - `not_possible`: status `not_possible`; sharing only as issue/draft.
pub fn apply_verification(
    target: &CaseTarget,
    round: &mut Round,
    config_dir: Option<&Path>,
) -> Result<serde_json::Value> {
    let st = crate::staging::Staging::open(&round.dir)?;
    let path = st.private().join(VERIFICATION_FILE);
    let input: VerificationInput = serde_json::from_slice(
        &std::fs::read(&path)
            .map_err(|e| ContribError::Input(format!("{}: {e}", path.display())))?,
    )
    .map_err(|e| ContribError::Input(format!("{}: {e}", path.display())))?;
    let summary = VerificationSummary {
        session: input.session.clone(),
        ok: input.ok,
        deviation: input.deviation,
        not_checkable: input.not_checkable,
        deviations: input.deviations.clone(),
        reason: input.reason.clone(),
        ground_truth: None,
    };
    round.file.verification = Some(summary);
    let set_local = |round: &Round, s: &str| -> Result<()> {
        match config_dir {
            Some(c) => update_local(c, round, Some(s)),
            None => Ok(()),
        }
    };
    match input.outcome.as_str() {
        "deviation" => {
            round.set_status(
                status::DEVIATION,
                &format!("{} deviation(s) during verification", input.deviation),
            );
            set_local(round, local::status::DEVIATION)?;
            round.save()?;
            return Ok(serde_json::json!({ "status": round.file.status, "passed": false }));
        }
        "not_possible" => {
            round.set_status(
                status::NOT_POSSIBLE,
                input
                    .reason
                    .as_deref()
                    .unwrap_or("Verification not possible"),
            );
            set_local(round, local::status::NOT_POSSIBLE)?;
            std::fs::write(
                st.root.join("issue.md"),
                issue_text(round, "The results could not be verified on the device."),
            )?;
            round.save()?;
            return Ok(serde_json::json!({ "status": round.file.status, "passed": false }));
        }
        "verified" => {}
        other => {
            return Err(ContribError::Input(format!(
                "unknown verification outcome: {other}"
            )));
        }
    }
    input.verified_gate().map_err(ContribError::Input)?;
    // Ground truth from the device → private/truth.jsonl, then a new fixture (rewrites it to the
    // generated values).
    let mut entries = input.truth.clone();
    for e in &mut entries {
        e.origin = Some("device".into());
    }
    std::fs::write(
        st.private_truth(),
        flown6_catalog::truth::write_truth(&entries),
    )?;
    let ctx = crate::tools::ToolContext::new(Some(target.image.clone()), None, st.clone(), None);
    let mut synth = Vec::new();
    for (pk, ver, dev) in fixture_sources(&st) {
        match crate::tools::synthesize_fixture(&ctx, &dev, &pk, &ver) {
            Ok(v) => synth.push(v),
            Err(e) => synth.push(serde_json::json!({ "file": dev, "error": e.to_string() })),
        }
    }
    let reps = crate::staging::validate_staged(&st, None);
    let passed = !reps.is_empty() && reps.iter().all(|r| r.passed);
    let (m, t) = reps
        .iter()
        .flat_map(|r| r.checks.iter().filter(|c| c.check == "ground_truth"))
        .fold((0, 0), |(m, t), c| {
            (
                m + c
                    .details
                    .get("matched")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                t + c
                    .details
                    .get("entries")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            )
        });
    if let Some(v) = round.file.verification.as_mut() {
        v.ground_truth = Some(serde_json::json!({ "matched": m, "entries": t }));
    }
    if passed {
        round.file.descriptions = round.staged()?;
        round.set_status(
            status::VERIFIED,
            &format!("verified on the device, ground truth {m}/{t}"),
        );
        // sha256 cannot have changed (YAML unchanged); register again anyway.
        if let Some(c) = config_dir {
            let label = target.fall.manifest.name.clone();
            register_local(c, round, &label)?;
            update_local(c, round, Some(local::status::VERIFIED))?;
        }
        std::fs::write(st.root.join("pr.md"), pr_text(round, m, t))?;
    } else {
        round.note(&format!(
            "Ground truth from the device: check not passed ({m}/{t})"
        ));
        std::fs::write(
            st.root.join("issue.md"),
            issue_text(
                round,
                &format!(
                    "Confirmed on the device, but the check with this ground truth fails ({m}/{t})."
                ),
            ),
        )?;
    }
    round.save()?;
    Ok(serde_json::json!({
        "status": round.file.status, "passed": passed,
        "groundTruth": { "matched": m, "entries": t },
        "synthesize": synth,
        "validation": reps,
    }))
}

fn desc_list(round: &Round) -> String {
    round
        .file
        .descriptions
        .iter()
        .map(|d| format!("- `{}` v{}\n", d.id, d.version))
        .collect()
}

fn pr_text(round: &Round, m: u64, t: u64) -> String {
    let v = round.file.verification.clone().unwrap_or_default();
    format!(
        "New description file, created with FLOW Identify (`flowN6 contribute --case`).\n\n{}\n\
         **Verified on the device** (ADR 0060): {} checks ok, {} not checkable, no deviation.\n\
         Ground truth from the confirmed records, rewritten to the synthetic fixture: {m}/{t}.\n\n\
         The fixture is synthetic (`flowN6 synthesize`); the check runs again in CI.\n",
        desc_list(round),
        v.ok,
        v.not_checkable
    )
}

fn issue_text(round: &Round, why: &str) -> String {
    format!(
        "Description file for `{}` (FLOW Identify, case mode).\n\n{}\n{why}\n\n\
         **Not verified on the device** – draft, will not be merged as is.\n",
        round.file.package,
        desc_list(round)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_count_up_and_roundtrip() {
        let d = tempfile::tempdir().expect("tmp");
        let f = Fall::create(&d.path().join("fall"), "Test", None).expect("fall");
        let mut r1 = Round::create(&f, "A1", false, None).expect("r1");
        assert_eq!(r1.file.round, 1);
        r1.file.package = "com.x.y".into();
        r1.set_status(status::PENDING, "test");
        r1.save().expect("save");
        let r2 = Round::create(&f, "A1", true, Some(1)).expect("r2");
        assert_eq!(r2.file.round, 2);
        let all = list(&f);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].file.status, status::PENDING);
        assert_eq!(all[1].file.previous, Some(1));
        assert!(all[1].file.auto);
    }

    /// ADR 0060: "verified" needs at least three confirmed records – all of them if fewer
    /// records were planned.
    #[test]
    fn verified_gate_needs_min_ok() {
        let input = |ok: u32, truth: usize, deviation: u32, planned: Option<u32>| {
            let truth: Vec<serde_json::Value> = (0..truth)
                .map(|i| serde_json::json!({ "artifact": "a/b/c", "match": { "id": i } }))
                .collect();
            let v: VerificationInput = serde_json::from_value(serde_json::json!({
                "outcome": "verified", "ok": ok, "deviation": deviation, "truth": truth,
                "planned": planned,
            }))
            .expect("input");
            v
        };
        assert!(input(3, 3, 0, None).verified_gate().is_ok());
        assert!(input(7, 4, 0, Some(9)).verified_gate().is_ok());
        // Fewer than three records planned and all confirmed.
        assert!(input(2, 2, 0, Some(2)).verified_gate().is_ok());
        assert!(input(4, 1, 0, Some(1)).verified_gate().is_ok());
        // Too few: not all planned ones, or without proof that there are no more.
        assert!(input(2, 2, 0, Some(5)).verified_gate().is_err());
        assert!(input(1, 1, 0, None).verified_gate().is_err());
        assert!(input(2, 2, 0, None).verified_gate().is_err());
        // `ok` without ground truth does not count, nor does ground truth without `ok`.
        assert!(input(5, 0, 0, None).verified_gate().is_err());
        assert!(input(0, 5, 0, None).verified_gate().is_err());
        assert!(input(1, 5, 0, None).verified_gate().is_err());
        // A deviation rules out "verified".
        assert!(input(5, 5, 1, None).verified_gate().is_err());
    }
}
