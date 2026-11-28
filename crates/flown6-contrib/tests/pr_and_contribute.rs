//! Rule 5 (`pr`: no git/gh before a literal `yes`) and the guided mode with a
//! fake AgentRunner (no model, no network).

mod common;

use common::*;
use flown6_contrib::contribute::{AgentRunner, ContributeOptions, StepResult, contribute};
use flown6_contrib::pr::{CommandRunner, PUBLIC_SENTENCE, PrOptions, pr_flow};
use flown6_contrib::prompt::ScriptedPrompter;
use flown6_contrib::staging::Staging;
use flown6_contrib::tools::{self, ToolContext};
use serde_json::{Value as J, json};

#[derive(Default)]
struct Recorder {
    calls: Vec<String>,
}

impl CommandRunner for Recorder {
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        _cwd: Option<&std::path::Path>,
    ) -> flown6_contrib::Result<String> {
        self.calls.push(format!("{program} {}", args.join(" ")));
        Ok(match (program, args.first().map(String::as_str)) {
            ("gh", Some("api")) => "tester".into(),
            ("gh", Some("pr")) => "https://github.com/FLOW-N6/FLOW/pull/1".into(),
            ("gh", Some("issue")) => "https://github.com/FLOW-N6/FLOW/issues/2".into(),
            _ => String::new(),
        })
    }
}

/// Staging as after a successful agent run: description, synthetic fixture, truth.
fn prepared() -> (tempfile::TempDir, Staging) {
    let tmp = image_with_pii();
    let image = tmp.path().join("image");
    let st = staging_with_reference(tmp.path(), &image);
    let ctx = ToolContext::new(Some(image), Some(catalog()), st.clone(), None);
    tools::synthesize_fixture(&ctx, DB, "com.example.chat", "14.3.2").expect("synth");
    assert_eq!(tools::validate(&ctx).expect("validate")["passed"], true);
    (tmp, st)
}

fn opts(issue: bool) -> PrOptions {
    PrOptions {
        issue,
        repo: "FLOW-N6/FLOW".into(),
        base: "main".into(),
        catalog: Some(catalog()),
    }
}

#[test]
fn pr_runs_nothing_without_literal_yes() {
    let (_tmp, st) = prepared();
    for answers in [
        vec![],
        vec![""],
        vec!["y"],
        vec!["YES"],
        vec!["ja"],
        vec!["yes "],
        vec![" yes"],
        vec!["no"],
    ] {
        let mut rec = Recorder::default();
        let mut p = ScriptedPrompter::new(&answers);
        let e = pr_flow(&st, &opts(false), &mut p, &mut rec).expect_err("must abort");
        assert_eq!(e.exit_code(), 3, "{answers:?}");
        assert!(rec.calls.is_empty(), "git/gh before yes: {:?}", rec.calls);
        assert!(p.shown.iter().any(|s| s == PUBLIC_SENTENCE));
    }
}

#[test]
fn pr_shows_full_diff_and_pushes_after_yes() {
    let (_tmp, st) = prepared();
    let mut rec = Recorder::default();
    let mut p = ScriptedPrompter::new(&["yes"]);
    let r = pr_flow(&st, &opts(false), &mut p, &mut rec).expect("pr");
    assert_eq!(r.url, "https://github.com/FLOW-N6/FLOW/pull/1");
    assert_eq!(r.commit_message, "catalog(com.example.chat): messages v1");
    let shown = p.shown.join("\n");
    // Description file in full (unchanged compared to the catalog), fixture only as schema, truth.
    assert!(shown.contains("=== catalog/descriptions/android/com.example.chat/messages.yaml"));
    assert!(shown.contains("Table messages"), "{shown}");
    assert!(shown.contains("=== catalog/truth/com.example.chat/14.3.2/truth.jsonl"));
    assert!(!shown.contains("SQLite format 3"));
    assert!(rec.calls.iter().any(|c| c.starts_with("gh pr create --repo FLOW-N6/FLOW --base main --head tester:catalog/com.example.chat-messages-v1")));
    assert!(
        rec.calls
            .iter()
            .any(|c| c == "git commit -m catalog(com.example.chat): messages v1")
    );
    // private/ is never published.
    assert!(
        r.files
            .iter()
            .all(|f| !f.starts_with("private") && !f.contains("transcript"))
    );
}

/// Answers `yes` after something happened during display (like an agent running in parallel).
struct RacingPrompter<F: FnMut()> {
    before_answer: F,
    shown: Vec<String>,
}

impl<F: FnMut()> flown6_contrib::prompt::Prompter for RacingPrompter<F> {
    fn line(&mut self, _prompt: &str) -> flown6_contrib::Result<String> {
        (self.before_answer)();
        Ok("yes".into())
    }
    fn say(&mut self, text: &str) {
        self.shown.push(text.to_string());
    }
}

#[test]
fn pr_refuses_when_staging_changes_between_display_and_yes() {
    // Changed content of a file that was shown.
    let (_tmp, st) = prepared();
    let yaml = st
        .root
        .join("descriptions/android/com.example.chat/messages.yaml");
    let mut rec = Recorder::default();
    let mut p = RacingPrompter {
        before_answer: || {
            let mut t = std::fs::read_to_string(&yaml).expect("r");
            t.push_str("# afterwards\n");
            std::fs::write(&yaml, t).expect("w");
        },
        shown: Vec::new(),
    };
    let e = pr_flow(&st, &opts(false), &mut p, &mut rec).expect_err("changed");
    assert_eq!(e.exit_code(), 3, "{e}");
    assert!(
        rec.calls.is_empty(),
        "git/gh despite change: {:?}",
        rec.calls
    );
    assert!(!p.shown.iter().any(|l| l.contains("afterwards")));

    // New file that was never shown.
    let (_tmp, st) = prepared();
    let extra = st.root.join("findings/android/com.example.chat");
    let mut rec = Recorder::default();
    let mut p = RacingPrompter {
        before_answer: || {
            std::fs::create_dir_all(&extra).expect("mkdir");
            std::fs::write(extra.join("1.jsonl"), "{}\n").expect("w");
        },
        shown: Vec::new(),
    };
    let e = pr_flow(&st, &opts(false), &mut p, &mut rec).expect_err("new");
    assert_eq!(e.exit_code(), 3, "{e}");
    assert!(rec.calls.is_empty(), "{:?}", rec.calls);
}

#[test]
fn pr_display_escapes_terminal_control_sequences() {
    let (_tmp, st) = prepared();
    // PR text from the model: cursor up + erase line would hide the previous line in the terminal.
    std::fs::write(
        st.root.join("pr.md"),
        "Harmless.\n\u{1b}[1A\u{1b}[2Khidden\roverwritten\n",
    )
    .expect("w");
    let mut rec = Recorder::default();
    let mut p = ScriptedPrompter::new(&["no"]);
    pr_flow(&st, &opts(false), &mut p, &mut rec).expect_err("no");
    let shown = p.shown.join("\n");
    assert!(
        !shown.contains('\u{1b}') && !shown.contains('\r'),
        "{shown:?}"
    );
    assert!(shown.contains("\\u{1b}[1A\\u{1b}[2Khidden\\u{d}overwritten"));
}

#[test]
fn pr_rejects_option_like_repo_and_base_before_anything_runs() {
    let (_tmp, st) = prepared();
    for (repo, base) in [("--help", "main"), ("FLOW-N6/FLOW", "--upload-pack=x")] {
        let mut rec = Recorder::default();
        let o = PrOptions {
            repo: repo.into(),
            base: base.into(),
            ..opts(false)
        };
        let e = pr_flow(&st, &o, &mut ScriptedPrompter::new(&["yes"]), &mut rec).expect_err("bad");
        assert_eq!(e.exit_code(), 1, "{repo} {base}");
        assert!(rec.calls.is_empty());
    }
}

#[test]
fn issue_path_needs_issue_md_and_same_confirmation() {
    let (_tmp, st) = prepared();
    let mut rec = Recorder::default();
    let e = pr_flow(
        &st,
        &opts(true),
        &mut ScriptedPrompter::new(&["yes"]),
        &mut rec,
    )
    .expect_err("no issue.md");
    assert_eq!(e.exit_code(), 1);
    std::fs::write(st.root.join("issue.md"), "Timestamp does not match.\n").expect("w");
    let e = pr_flow(&st, &opts(true), &mut ScriptedPrompter::new(&[]), &mut rec).expect_err("eof");
    assert_eq!(e.exit_code(), 3);
    assert!(rec.calls.is_empty());
    let r = pr_flow(
        &st,
        &opts(true),
        &mut ScriptedPrompter::new(&["yes"]),
        &mut rec,
    )
    .expect("issue");
    assert_eq!(r.kind, "issue");
    assert!(rec.calls.iter().any(|c| c.starts_with("gh issue create")));
}

#[test]
fn pr_refuses_pii_in_staged_findings() {
    let (_tmp, st) = prepared();
    let f = st.root.join("findings/android/com.example.chat");
    std::fs::create_dir_all(&f).expect("mkdir");
    std::fs::write(f.join("14.3.2.jsonl"), r#"{"kind":"caveat","path":"x","detail":"contact hans.meier@mailbox.zz","evidence":{"fixture_sha256":"0","app_version":"14.3.2"},"by":"t"}"#).expect("w");
    let mut rec = Recorder::default();
    let e = pr_flow(
        &st,
        &opts(false),
        &mut ScriptedPrompter::new(&["yes"]),
        &mut rec,
    )
    .expect_err("pii");
    assert_eq!(e.exit_code(), 2);
    assert!(rec.calls.is_empty());
}

/// Fake agent: writes the reference description in step `write` via the same tools as the real one.
struct FakeAgent {
    ctx: ToolContext,
    steps: Vec<String>,
}

impl AgentRunner for FakeAgent {
    fn run(
        &mut self,
        step: &str,
        attempt: u32,
        tools_allowed: &[&str],
        context: J,
    ) -> flown6_contrib::Result<StepResult> {
        self.steps.push(format!("{step}#{attempt}"));
        assert!(
            tools_allowed
                .iter()
                .all(|t| flown6_contrib::mcp::TOOL_NAMES.contains(t))
        );
        Ok(match step {
            "triage" => {
                assert!(context.get("untouched").is_some());
                StepResult {
                    ok: true,
                    summary: "3 gaps".into(),
                    data: json!({"proposals": [{"package": "com.example.chat", "file_type": "sqlite", "reason": "msgstore.db untouched"}]}),
                }
            }
            "truth_questions" => StepResult {
                ok: true,
                summary: String::new(),
                data: json!({"questions": ["What was the first message?"]}),
            },
            "truth" => {
                let entries: Vec<J> = std::fs::read_to_string(reference_truth())
                    .expect("t")
                    .lines()
                    .map(|l| serde_json::from_str(l).expect("j"))
                    .collect();
                StepResult {
                    ok: true,
                    summary: String::new(),
                    data: json!({"entries": entries}),
                }
            }
            "write" => {
                tools::write_description(
                    &self.ctx,
                    &std::fs::read_to_string(reference_yaml()).expect("y"),
                    None,
                )?;
                tools::synthesize_fixture(&self.ctx, DB, "com.example.chat", "14.3.2")?;
                StepResult {
                    ok: true,
                    summary: "timestamp unix_ms".into(),
                    data: json!({"passed": true}),
                }
            }
            _ => StepResult {
                ok: true,
                summary: String::new(),
                data: json!({"pr_text": "Chat messages for Example Chat."}),
            },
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

#[test]
fn guided_flow_runs_seven_steps() {
    let tmp = image_with_pii();
    let image = tmp.path().join("image");
    let staging = tmp.path().join("staging");
    let st = Staging::open(&staging).expect("st");
    let mut agent = FakeAgent {
        ctx: ToolContext::new(Some(image.clone()), Some(catalog()), st.clone(), None),
        steps: Vec::new(),
    };
    let o = ContributeOptions {
        image,
        catalog: catalog(),
        staging: staging.clone(),
        truth_dir: tmp.path().join("truth"),
        case: None,
        config_dir: None,
        model_context: None,
    };
    // Choice 1, answer to the question, verification package: do not share, then `yes`.
    let mut p = ScriptedPrompter::new(&["1", "hallo um 14:03", "n", "yes"]);
    let mut rec = Recorder::default();
    let r = contribute(&o, Ok(&NoModel), &mut agent, &mut p, &mut rec).expect("contribute");
    assert_eq!(r.status, "pr");
    assert!(r.passed);
    for (i, s) in [
        "Start",
        "Run",
        "Selection",
        "Ground Truth",
        "Write and validate",
        "Diff",
        "Result",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            p.shown.iter().any(|l| l == &format!("[{}/7] {s}", i + 1)),
            "step {s} missing"
        );
    }
    assert!(
        p.shown
            .iter()
            .any(|l| l.starts_with("Attempt 1: timestamp unix_ms, ground truth 3/3")),
        "{:?}",
        p.shown
    );
    assert_eq!(
        agent.steps,
        vec![
            "triage#1",
            "truth_questions#1",
            "truth#1",
            "write#1",
            "handoff#1"
        ]
    );
    // Only staging/ was written; temporary files are in staging/private/tmp and are gone.
    let leftovers: Vec<_> = walk(&staging.join("private/tmp"));
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn guided_flow_aborts_on_eof_and_without_model() {
    let tmp = image_with_pii();
    let image = tmp.path().join("image");
    let staging = tmp.path().join("staging");
    let st = Staging::open(&staging).expect("st");
    let o = ContributeOptions {
        image: image.clone(),
        catalog: catalog(),
        staging,
        truth_dir: tmp.path().join("truth"),
        case: None,
        config_dir: None,
        model_context: None,
    };
    let mut agent = FakeAgent {
        ctx: ToolContext::new(Some(image.clone()), Some(catalog()), st.clone(), None),
        steps: Vec::new(),
    };
    let e = contribute(
        &o,
        Ok(&NoModel),
        &mut agent,
        &mut ScriptedPrompter::new(&[]),
        &mut Recorder::default(),
    )
    .expect_err("eof");
    assert_eq!(e.exit_code(), 3);
    let mut agent = FakeAgent {
        ctx: ToolContext::new(Some(image), Some(catalog()), st, None),
        steps: Vec::new(),
    };
    let e = contribute(
        &o,
        Err(flown6_contrib::ContribError::Input(
            flown6_contrib::model::NO_MODEL_HELP.into(),
        )),
        &mut agent,
        &mut ScriptedPrompter::new(&["1"]),
        &mut Recorder::default(),
    )
    .expect_err("no model");
    assert_eq!(e.exit_code(), 1);
    assert!(agent.steps.is_empty(), "without a model it ends in step 1");
}
