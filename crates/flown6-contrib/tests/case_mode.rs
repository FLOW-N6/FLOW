//! Case mode (ADR 0060): analysis for an existing case without questions, local catalog,
//! supplement source, applying verification, discarding a round. Fake agent, no model and network.

mod common;

use common::*;
use flown6_case::fall::Fall;
use flown6_contrib::contribute::{
    AgentRunner, CaseMode, ContributeOptions, StepResult, contribute,
};
use flown6_contrib::prompt::ScriptedPrompter;
use flown6_contrib::round::{self, Round};
use flown6_contrib::staging::Staging;
use flown6_contrib::tools::{self, ToolContext};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

/// Writes the reference description in step `write`; follows the staging switch per round.
struct FakeAgent {
    image: PathBuf,
    catalog: PathBuf,
    ctx: Option<ToolContext>,
    steps: Vec<String>,
    contexts: Vec<J>,
}

impl AgentRunner for FakeAgent {
    fn set_staging(&mut self, root: &Path) {
        self.ctx = Some(ToolContext::new(
            Some(self.image.clone()),
            Some(self.catalog.clone()),
            Staging::open(root).expect("staging"),
            None,
        ));
    }

    fn run(
        &mut self,
        step: &str,
        attempt: u32,
        _tools: &[&str],
        context: J,
    ) -> flown6_contrib::Result<StepResult> {
        self.steps.push(format!("{step}#{attempt}"));
        self.contexts.push(context.clone());
        let ctx = self.ctx.as_ref().expect("set_staging before run");
        Ok(match step {
            "triage" => StepResult {
                ok: true,
                summary: String::new(),
                data: json!({"proposals": [{"package": "com.example.chat", "file_type": "sqlite", "reason": "msgstore.db untouched"}]}),
            },
            "write" => {
                assert_eq!(context["ground_truth"], "device_verification");
                tools::write_description(
                    ctx,
                    &std::fs::read_to_string(reference_yaml()).expect("y"),
                    None,
                )?;
                tools::synthesize_fixture(ctx, DB, "com.example.chat", "14.3.2")?;
                StepResult {
                    ok: true,
                    summary: "timestamp unix_ms".into(),
                    data: json!({"passed": true}),
                }
            }
            other => panic!("step {other} not expected in case mode"),
        })
    }
}

struct NoModel;
impl flown6_contrib::model::Model for NoModel {
    fn label(&self) -> String {
        "Testmodell".into()
    }
    fn complete(
        &self,
        _: &str,
        _: &[flown6_contrib::model::Part],
    ) -> flown6_contrib::Result<String> {
        panic!("no model call expected")
    }
}

struct NoForge;
impl flown6_contrib::pr::CommandRunner for NoForge {
    fn run(&mut self, p: &str, _: &[String], _: Option<&Path>) -> flown6_contrib::Result<String> {
        panic!("no git/gh in case mode: {p}")
    }
}

/// Empty catalog (the reference description must not be official, otherwise it is not new)
/// and a case with one exhibit from the image.
fn setup(tmp: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let image = tmp.join("image");
    let cat = tmp.join("catalog");
    std::fs::create_dir_all(cat.join("descriptions")).expect("mkdir");
    let case_dir = tmp.join("case");
    std::fs::create_dir_all(&case_dir).expect("mkdir");
    let case = case_dir.join("case.db");
    let catalog = flown6_catalog::Catalog::load(&cat).expect("cat");
    let img = flown6_image::open_image(&image).expect("img");
    flown6_engine::run(
        &catalog,
        img.as_ref(),
        &case,
        &flown6_engine::RunOptions {
            image_label: image.display().to_string(),
            write_report: true,
            ..Default::default()
        },
        &mut |_| {},
    )
    .expect("run");
    (image, cat, case)
}

fn run_case(
    cat: &Path,
    case: &Path,
    cfg: &Path,
    image: &Path,
    previous: Option<u32>,
) -> (flown6_contrib::contribute::ContributeResult, FakeAgent) {
    let target = round::resolve_case(case, None, "tester").expect("target");
    let o = ContributeOptions {
        image: target.image.clone(),
        catalog: cat.to_path_buf(),
        staging: round::rounds_dir(&target.fall).join("scan"),
        truth_dir: round::rounds_dir(&target.fall).join("truth"),
        case: Some(CaseMode {
            target,
            auto: true,
            package: None,
            config_dir: Some(cfg.to_path_buf()),
            author: "tester".into(),
            previous,
        }),
        config_dir: Some(cfg.to_path_buf()),
        model_context: None,
    };
    let mut agent = FakeAgent {
        image: image.to_path_buf(),
        catalog: cat.to_path_buf(),
        ctx: None,
        steps: vec![],
        contexts: vec![],
    };
    // No answers: a question would be an error (EOF).
    let mut p = ScriptedPrompter::new(&[]);
    let r = contribute(&o, Ok(&NoModel), &mut agent, &mut p, &mut NoForge).expect("contribute");
    (r, agent)
}

#[test]
fn auto_round_builds_supplement_then_verification_finishes_it() {
    let tmp = image_with_pii();
    let (image, cat, case) = setup(tmp.path());
    let cfg = tmp.path().join("cfg");

    // Single case file → becomes a case next to it.
    let (r, agent) = run_case(&cat, &case, &cfg, &image, None);
    assert_eq!(r.status, "pending_verification", "{r:?}");
    assert_eq!(agent.steps, vec!["triage#1", "write#1"]);
    let fall_dir = flown6_case::fall::wrap_dir(&case);
    assert_eq!(
        r.fall.as_deref(),
        Some(fall_dir.display().to_string().as_str())
    );
    let fall = Fall::open(&fall_dir).expect("fall");
    let sup = fall.exhibit("A1-E1").expect("supplement source");
    assert_eq!(sup.supplement.as_ref().map(|s| s.round), Some(1));
    // The original case file is exhibit A1 and unchanged at its old location.
    assert!(case.is_file());

    // Supplement source: only the new description, marked as local.
    let sc = rusqlite::Connection::open(fall.case_path(sup)).expect("sup");
    let n: i64 = sc
        .query_row(
            "SELECT count(*) FROM artifacts WHERE description_id = 'android/com.example.chat/messages'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert!(n > 0);
    let local: String = sc
        .query_row(
            "SELECT value FROM meta WHERE key = 'local_descriptions'",
            [],
            |r| r.get(0),
        )
        .expect("meta");
    assert!(
        local.contains("android/com.example.chat/messages"),
        "{local}"
    );
    drop(sc);

    // Local catalog: registered, included in the next Processing.
    let lc = flown6_catalog::local::LocalCatalog::load(&cfg).expect("lc");
    let e = lc.get("android/com.example.chat/messages").expect("entry");
    assert_eq!(e.status, "pending");
    let mut base = flown6_catalog::Catalog::load(&cat).expect("cat");
    let m = flown6_catalog::local::with_local(&mut base, &lc);
    assert_eq!(m.added.len(), 1);

    // Round: pending, fixture synthetic, ground truth still empty.
    let mut round = Round::by_number(&fall, 1).expect("round");
    assert_eq!(round.file.status, round::status::PENDING);
    assert_eq!(round.file.package, "com.example.chat");

    // Device verification: confirmed records (here the reference ground truth, which matches the
    // image) → verified, new fixture, full check, PR text.
    let truth: Vec<J> = std::fs::read_to_string(reference_truth())
        .expect("t")
        .lines()
        .map(|l| serde_json::from_str(l).expect("j"))
        .collect();
    let st = Staging::open(&round.dir).expect("st");
    std::fs::write(
        st.private().join(round::VERIFICATION_FILE),
        serde_json::to_vec(&json!({
            "outcome": "verified", "session": "s-1", "ok": 3, "deviation": 0, "notCheckable": 1,
            "deviations": [], "truth": truth,
        }))
        .expect("json"),
    )
    .expect("write");
    let target = round::resolve_case(&fall_dir, Some("A1"), "tester").expect("target");
    let v = round::apply_verification(&target, &mut round, Some(&cfg)).expect("apply");
    assert_eq!(v["passed"], true, "{v:#}");
    assert_eq!(round.file.status, round::status::VERIFIED);
    let pr = std::fs::read_to_string(round.dir.join("pr.md")).expect("pr.md");
    assert!(pr.contains("Verified on the device"), "{pr}");
    let lc = flown6_catalog::local::LocalCatalog::load(&cfg).expect("lc");
    assert_eq!(
        lc.get("android/com.example.chat/messages")
            .map(|e| e.status.as_str()),
        Some("verified")
    );
    // Real values only under private/: the published ground truth is rewritten.
    let published =
        std::fs::read_to_string(round.dir.join("truth/com.example.chat/14.3.2/truth.jsonl"))
            .expect("truth");
    assert!(published.contains("\"artifact\""));
    assert_eq!(
        flown6_contrib::pr::published_files(&st)
            .iter()
            .filter(|f| f.starts_with("private"))
            .count(),
        0
    );

    // The next search knows the local description: it counts in the run and is reported.
    let scan = Staging::open(&round::rounds_dir(&fall).join("scan")).expect("scan");
    let ctx = flown6_contrib::tools::ToolContext::new(
        Some(image.clone()),
        Some(cat.clone()),
        scan.clone(),
        None,
    )
    .with_local_catalog(Some(&cfg));
    let rep = flown6_contrib::tools::run_report(&ctx).expect("report");
    assert_eq!(
        rep["local_descriptions"],
        json!([{ "id": "android/com.example.chat/messages", "status": "verified" }]),
        "{:#}",
        rep["local_descriptions"]
    );
    assert_eq!(rep["totals"]["descriptions_hit"], 1, "{:#}", rep["totals"]);
    // Without the local catalog it remains a gap.
    let ctx = flown6_contrib::tools::ToolContext::new(Some(image), Some(cat), scan, None);
    let rep = flown6_contrib::tools::run_report(&ctx).expect("report");
    assert!(rep.get("local_descriptions").is_none());
    assert_eq!(rep["totals"]["descriptions_hit"], 0, "{:#}", rep["totals"]);
}

#[test]
fn deviation_then_new_round_rejects_old_supplement() {
    let tmp = image_with_pii();
    let (image, cat, case) = setup(tmp.path());
    let cfg = tmp.path().join("cfg");
    let (r, _) = run_case(&cat, &case, &cfg, &image, None);
    assert_eq!(r.status, "pending_verification");
    let fall_dir = flown6_case::fall::wrap_dir(&case);

    // Deviation during verification.
    let fall = Fall::open(&fall_dir).expect("fall");
    let mut round = Round::by_number(&fall, 1).expect("round");
    let st = Staging::open(&round.dir).expect("st");
    std::fs::write(
        st.private().join(round::VERIFICATION_FILE),
        serde_json::to_vec(&json!({
            "outcome": "deviation", "ok": 2, "deviation": 1,
            "deviations": [{"descriptionId": "android/com.example.chat/messages", "deviation": "time", "field": "timestamp"}],
        }))
        .expect("json"),
    )
    .expect("write");
    let target = round::resolve_case(&fall_dir, Some("A1"), "tester").expect("target");
    round::apply_verification(&target, &mut round, Some(&cfg)).expect("apply");
    assert_eq!(round.file.status, round::status::DEVIATION);

    // New round with the feedback: package from the old round, feedback in the context.
    let (r2, agent) = run_case(&cat, &fall_dir, &cfg, &image, Some(1));
    assert_eq!(r2.status, "pending_verification");
    assert_eq!(agent.steps, vec!["write#1"]);
    let ctx = agent.contexts.last().expect("ctx");
    assert_eq!(ctx["feedback"][0]["deviation"], "time");
    let fall = Fall::open(&fall_dir).expect("fall");
    assert!(fall.exhibit("A1-E1").is_none(), "old supplement detached");
    assert!(fall.exhibit("A1-E2").is_some());
    assert_eq!(
        Round::by_number(&fall, 1).expect("r1").file.status,
        round::status::REJECTED
    );
    // Local catalog points to the new round.
    let lc = flown6_catalog::local::LocalCatalog::load(&cfg).expect("lc");
    let e = lc.get("android/com.example.chat/messages").expect("entry");
    assert!(e.root.ends_with("contrib/2"), "{:?}", e.root);

    // Cancel: supplement detached, local entry gone, the supplement's case file stays.
    let mut fall = Fall::open(&fall_dir).expect("fall");
    let mut r = Round::by_number(&fall, 2).expect("r2");
    round::reject(&mut fall, &mut r, Some(&cfg), "tester", "abgebrochen").expect("reject");
    assert!(fall.exhibit("A1-E2").is_none());
    assert!(fall.exhibit_dir("A1-E2").join("case.db").is_file());
    let lc = flown6_catalog::local::LocalCatalog::load(&cfg).expect("lc");
    assert!(lc.get("android/com.example.chat/messages").is_none());
}

/// A case alone is not enough: the search reads the image. If the image is no longer where the
/// case records it (moved, case passed on without it), it has to be given in addition.
#[test]
fn moved_image_must_be_given_with_the_case() {
    let tmp = image_with_pii();
    let (image, _cat, case) = setup(tmp.path());
    let moved = tmp.path().join("moved-image");
    std::fs::rename(&image, &moved).expect("move");

    let Err(e) = round::resolve_case(&case, None, "tester") else {
        panic!("the recorded image is gone");
    };
    assert!(e.to_string().contains("--image"), "{e}");

    let t = round::resolve_case_with(&case, None, "tester", Some(&moved)).expect("given image");
    assert_eq!(t.image, moved);
    assert!(t.image_given);
    // The case keeps what it recorded.
    let recorded = t.fall.image_path(&t.fall.manifest.exhibits[0]);
    assert_ne!(recorded.as_deref(), Some(moved.as_path()));

    let missing = tmp.path().join("nowhere");
    assert!(round::resolve_case_with(&case, None, "tester", Some(&missing)).is_err());
}

/// Every path that rewrites a registered description keeps `Entry.sha256` in step with the
/// file: the hash check of the local catalog (ADR 0060) must not drop a verified description,
/// but a file changed by hand after the last registration is refused.
#[test]
fn registered_hash_follows_rewrites_and_refuses_later_edits() {
    use flown6_catalog::local::{LocalCatalog, with_local};
    let tmp = image_with_pii();
    let (image, cat, case) = setup(tmp.path());
    let cfg = tmp.path().join("cfg");
    let (r, _) = run_case(&cat, &case, &cfg, &image, None);
    assert_eq!(r.status, "pending_verification", "{r:?}");
    let fall_dir = flown6_case::fall::wrap_dir(&case);
    let fall = Fall::open(&fall_dir).expect("fall");
    let mut round = Round::by_number(&fall, 1).expect("round");
    let st = Staging::open(&round.dir).expect("st");
    let yaml = st
        .descriptions()
        .into_iter()
        .next()
        .expect("description file");
    let id = "android/com.example.chat/messages";
    let sha_of = |p: &Path| flown6_catalog::load::sha256_hex(&std::fs::read(p).expect("read"));

    // Registered with the hash of the file as validated.
    let lc = LocalCatalog::load(&cfg).expect("lc");
    assert_eq!(lc.get(id).expect("entry").sha256, sha_of(&yaml));

    // The description is rewritten before the verification is applied (e.g. a repair of the
    // round): applying registers the new content.
    let text = std::fs::read_to_string(&yaml).expect("yaml");
    std::fs::write(&yaml, format!("{text}# rewritten in the round\n")).expect("rewrite");
    let truth: Vec<J> = std::fs::read_to_string(reference_truth())
        .expect("t")
        .lines()
        .map(|l| serde_json::from_str(l).expect("j"))
        .collect();
    std::fs::write(
        st.private().join(round::VERIFICATION_FILE),
        serde_json::to_vec(&json!({
            "outcome": "verified", "session": "s-1", "ok": 3, "deviation": 0, "notCheckable": 1,
            "deviations": [], "truth": truth,
        }))
        .expect("json"),
    )
    .expect("write");
    let target = round::resolve_case(&fall_dir, Some("A1"), "tester").expect("target");
    let v = round::apply_verification(&target, &mut round, Some(&cfg)).expect("apply");
    assert_eq!(v["passed"], true, "{v:#}");
    let lc = LocalCatalog::load(&cfg).expect("lc");
    let e = lc.get(id).expect("entry");
    assert_eq!(e.status, "verified");
    assert_eq!(
        e.sha256,
        sha_of(&yaml),
        "registered hash follows the rewrite"
    );
    let mut base = flown6_catalog::Catalog::load(&cat).expect("cat");
    let m = with_local(&mut base, &lc.active(false));
    assert_eq!(m.added, vec![id.to_string()], "{m:?}");
    assert!(m.refused.is_empty(), "{m:?}");

    // Sharing only changes the status; the hash stays valid.
    round::update_local(&cfg, &round, Some(flown6_catalog::local::status::SHARED)).expect("shared");
    let lc = LocalCatalog::load(&cfg).expect("lc");
    let mut base = flown6_catalog::Catalog::load(&cat).expect("cat");
    assert_eq!(with_local(&mut base, &lc.active(false)).added.len(), 1);

    // Edited by hand afterwards: refused.
    std::fs::write(&yaml, format!("{text}# edited later\n")).expect("edit");
    let mut base = flown6_catalog::Catalog::load(&cat).expect("cat");
    let m = with_local(&mut base, &lc.active(false));
    assert!(m.added.is_empty(), "{m:?}");
    assert_eq!(m.refused.len(), 1, "{m:?}");
}
