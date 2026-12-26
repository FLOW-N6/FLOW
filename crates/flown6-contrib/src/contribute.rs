//! `flowN6 contribute`: the guided mode for contributors without code (section 9).
//!
//! Seven steps on rails with a progress line (`[3/7] Ground Truth`), one question or confirmation
//! each. The model work is done by an exchangeable [`AgentRunner`] (default: the thin TypeScript
//! runner in `agent/runner/` based on pi, see ADR 0001), which gets only the MCP tools of
//! `flowN6 mcp`. Everything that goes to the model is in `staging/transcript.jsonl`.
//! Aborting (Ctrl+C, EOF) leaves only `staging/` behind.

use crate::model::Model;
use crate::pr::{CommandRunner, PrOptions, pr_flow, visible};
use crate::prompt::{Color, Prompter, colored};
use crate::staging::{Session, Staging, validate_staged};
use crate::tools::ToolContext;
use crate::{ContribError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::path::PathBuf;

pub const STEPS: [&str; 7] = [
    "Start",
    "Run",
    "Selection",
    "Ground Truth",
    "Write and validate",
    "Diff",
    "Result",
];
pub const MAX_ATTEMPTS: u32 = 3;
pub const RUNNER_PROTOCOL: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StepResult {
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub data: J,
}

/// Adapter between the guided mode and the agent base: `run(step, tools, context) -> StepResult`.
pub trait AgentRunner {
    fn run(&mut self, step: &str, attempt: u32, tools: &[&str], context: J) -> Result<StepResult>;
    /// Switches the staging folder (case mode: one round per package, ADR 0060).
    fn set_staging(&mut self, _root: &std::path::Path) {}
}

/// Says which context window the model's server reports, and stops if no step fits into it.
fn context_ok(p: &mut dyn Prompter, context: Option<u64>) -> Result<()> {
    let Some(n) = context else { return Ok(()) };
    let min = crate::model::MIN_CONTEXT;
    if n < min {
        let e = ContribError::Input(format!(
            "The model is loaded with a context window of {n} tokens. The search needs at least {min}, better 32000 or more: load the model with a larger context length in its server (LM Studio: \"Context Length\" when loading; Ollama: num_ctx) and start again."
        ));
        p.say(&colored(&e.to_string(), Color::Red));
        return Err(e);
    }
    p.say(&format!("Context window of the model: {n} tokens"));
    Ok(())
}

/// Starts the runner as a process (protocol: one JSON line on stdin, last stdout line = StepResult).
pub struct ProcessRunner {
    pub command: Vec<String>,
    pub prompt_dir: PathBuf,
    pub mcp_command: String,
    pub mcp_args: Vec<String>,
    pub transcript: PathBuf,
    /// Additional environment for the runner (network level `FLOWN6_NET`, `FLOWN6_NET_HOSTS`).
    pub env: Vec<(String, String)>,
    /// Model on this machine: start the runner isolated so that its only way out is this host
    /// and port, the local model (Linux: network namespace, macOS: sandbox profile;
    /// [`crate::sandbox`]).
    pub sandbox: Option<(String, u16)>,
    /// The reason the namespace is not used was said already (once per run).
    pub sandbox_said: bool,
}

impl AgentRunner for ProcessRunner {
    fn set_staging(&mut self, root: &std::path::Path) {
        if let Some(i) = self.mcp_args.iter().position(|a| a == "--staging")
            && let Some(v) = self.mcp_args.get_mut(i + 1)
        {
            *v = root.display().to_string();
        }
        self.transcript = root.join("transcript.jsonl");
    }

    fn run(&mut self, step: &str, attempt: u32, tools: &[&str], context: J) -> Result<StepResult> {
        use std::io::Write;
        let (prog, args) = self
            .command
            .split_first()
            .ok_or_else(|| ContribError::Input("--agent-runner is empty".into()))?;
        let req = json!({
            "protocol": RUNNER_PROTOCOL, "step": step, "attempt": attempt,
            "prompt_dir": self.prompt_dir, "tools": tools, "context": context,
            "mcp": { "command": self.mcp_command, "args": self.mcp_args },
            "transcript": self.transcript,
        });
        let bridge = match &self.sandbox {
            Some((host, port)) => match crate::sandbox::NetSandbox::start(host, *port) {
                Ok(b) => Some(b),
                Err(why) => {
                    if !self.sandbox_said {
                        flown6_log::warn!(crate::diag::codes::NO_SANDBOX);
                        flown6_log::say(&format!(
                            "Network isolation not used ({why}); the runner's network guard alone applies."
                        ));
                        self.sandbox_said = true;
                    }
                    None
                }
            },
            None => None,
        };
        let wrapped = bridge.as_ref().map(|b| b.wrap(&self.command));
        let (prog, args) = match &wrapped {
            Some(w) => w.split_first().unwrap_or((prog, args)),
            None => (prog, args),
        };
        let mut child = std::process::Command::new(prog)
            .args(args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .envs(bridge.as_ref().and_then(|b| b.env()))
            // Diagnostic log of the agent (ADR 0090): technical events only, next to ours.
            .envs(agent_log_env())
            .no_console_window()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .map_err(|e| ContribError::Input(format!("Agent runner `{prog}` cannot be started ({e}); install Node.js ≥ 22.19 and run `npm ci` in agent/")))?;
        if let Some(mut stdin) = child.stdin.take() {
            writeln!(stdin, "{req}")?;
        }
        let out = child.wait_with_output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let last = text
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .ok_or_else(|| {
                ContribError::Internal(format!(
                    "Agent runner returned no result (exit {})",
                    out.status
                ))
            })?;
        serde_json::from_str(last)
            .map_err(|e| ContribError::Internal(format!("Agent runner response unreadable: {e}")))
    }
}

/// On Windows start without its own console window (the desktop app has no console).
pub trait NoConsoleWindow {
    fn no_console_window(&mut self) -> &mut Self;
}

impl NoConsoleWindow for std::process::Command {
    #[cfg(windows)]
    fn no_console_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        self.creation_flags(CREATE_NO_WINDOW)
    }
    #[cfg(not(windows))]
    fn no_console_window(&mut self) -> &mut Self {
        self
    }
}

pub struct ContributeOptions {
    pub image: PathBuf,
    pub catalog: PathBuf,
    pub staging: PathBuf,
    pub truth_dir: PathBuf,
    /// Analysis for an existing case (ADR 0060); `None` = as before, with a PR at the end.
    pub case: Option<CaseMode>,
    /// Config folder with the local catalog (ADR 0060): what is already described locally counts as
    /// covered in the run report. `None`: only the official catalog.
    pub config_dir: Option<PathBuf>,
    /// Context window in tokens the model's server runs the model with, if known
    /// (`ModelConfig::context_window`): the search stops at once if it is too small, and the
    /// selection step gets a list that fits.
    pub model_context: Option<u64>,
}

/// Case mode (ADR 0060): ground truth from device verification, local catalog,
/// supplement source, no PR in the same flow.
pub struct CaseMode {
    pub target: crate::round::CaseTarget,
    /// No questions: all proposals (at most three packages).
    pub auto: bool,
    /// Preset package (skips the selection).
    pub package: Option<String>,
    /// Config folder with `catalog-local.json`.
    pub config_dir: Option<PathBuf>,
    pub author: String,
    /// New analysis round for this round (after a deviation in verification).
    pub previous: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContributeResult {
    pub status: &'static str,
    pub url: Option<String>,
    pub staging: String,
    pub attempts: u32,
    pub passed: bool,
    /// Case mode: rounds with status and supplement source.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<J>,
    /// Case mode: case folder in which verification starts on opening.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fall: Option<String>,
}

fn progress(p: &mut dyn Prompter, n: usize) {
    p.say(&format!("[{}/7] {}", n, STEPS[n - 1]));
}

/// Tools the agent gets per step (subset of the MCP tools).
fn step_tools(step: &str) -> Vec<&'static str> {
    match step {
        "triage" => vec!["flown6_run_report", "flown6_list_files", "flown6_findings"],
        "truth_questions" | "truth" => {
            vec!["flown6_inspect", "flown6_sample", "flown6_ask_truth"]
        }
        "write" => vec![
            "flown6_list_files",
            "flown6_inspect",
            "flown6_sample",
            "flown6_findings",
            "flown6_write_description",
            "flown6_synthesize_fixture",
            "flown6_validate",
            "flown6_ask_truth",
        ],
        _ => vec!["flown6_validate", "flown6_findings"],
    }
}

fn truth_counts(reps: &[flown6_engine::validate::ValidationReport]) -> (u64, u64) {
    let mut m = 0;
    let mut t = 0;
    for r in reps {
        for c in r.checks.iter().filter(|c| c.check == "ground_truth") {
            m += c.details.get("matched").and_then(J::as_u64).unwrap_or(0);
            t += c.details.get("entries").and_then(J::as_u64).unwrap_or(0);
        }
    }
    (m, t)
}

pub fn contribute(
    opts: &ContributeOptions,
    model: std::result::Result<&dyn Model, ContribError>,
    runner: &mut dyn AgentRunner,
    p: &mut dyn Prompter,
    forge: &mut dyn CommandRunner,
) -> Result<ContributeResult> {
    if opts.case.is_some() {
        return contribute_case(opts, model, runner, p);
    }
    let st = Staging::open(&opts.staging)?;
    // 1. Start
    progress(p, 1);
    let catalog = flown6_catalog::Catalog::load(&opts.catalog)
        .map_err(|e| ContribError::Input(e.to_string()))?;
    p.say(&format!("Image: {}", opts.image.display()));
    p.say(&format!(
        "Catalog: {} ({})",
        opts.catalog.display(),
        catalog.version()
    ));
    let material = crate::truth_extract::scan_material(&opts.truth_dir);
    p.say(&format!(
        "Ground-truth material in {}: {}",
        opts.truth_dir.display(),
        if material.is_empty() {
            "none".to_string()
        } else {
            material
                .iter()
                .map(|m| m.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    let model = match model {
        Ok(m) => m,
        Err(e) => {
            p.say(&colored(&e.to_string(), Color::Red));
            return Err(e);
        }
    };
    p.say(&format!("Model: {}", model.label()));
    context_ok(p, opts.model_context)?;
    st.save_session(&Session {
        image: Some(opts.image.display().to_string()),
        catalog: Some(opts.catalog.display().to_string()),
        truth_dir: Some(opts.truth_dir.display().to_string()),
        ..st.session()
    })?;
    let ctx = ToolContext::new(
        Some(opts.image.clone()),
        Some(opts.catalog.clone()),
        st.clone(),
        Some(opts.truth_dir.clone()),
    )
    .with_local_catalog(opts.config_dir.as_deref());

    // 2. Run
    progress(p, 2);
    p.say("Running the catalog against the image …");
    let report = crate::tools::run_report(&ctx)?;
    let tot = &report["totals"];
    p.say(&format!(
        "{} description files checked, {} hit, {} packages with untouched files",
        tot["descriptions_checked"], tot["descriptions_hit"], tot["packages_with_untouched_files"]
    ));
    say_local(p, &report);

    // 3. Selection
    progress(p, 3);
    p.say("The agent is looking for the most promising gaps …");
    let names: Vec<String> = material.iter().map(|m| m.name.clone()).collect();
    let tri = runner.run("triage", 1, &step_tools("triage"), json!({ "uncovered": uncovered_files(&report), "untouched": triage_untouched(&report, opts.model_context), "totals": report["totals"], "local_descriptions": report["local_descriptions"], "truth_files": names }))?;
    let proposals: Vec<J> = tri
        .data
        .get("proposals")
        .and_then(J::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .take(3)
        .collect();
    if proposals.is_empty() && !tri.ok {
        p.say(&visible(&format!("Selection failed: {}", tri.summary)));
    }
    for (i, pr) in proposals.iter().enumerate() {
        // Text from the model: make control characters visible before it goes to the terminal.
        p.say(&visible(&format!(
            "  [{}] {} ({}) – {}",
            i + 1,
            pr["package"].as_str().unwrap_or("?"),
            pr["file_type"].as_str().unwrap_or("?"),
            pr["reason"].as_str().unwrap_or("")
        )));
    }
    let package = ask_packages(p, &proposals, &report, false)?
        .into_iter()
        .next()
        .unwrap_or_default();
    if package.is_empty() {
        return Err(ContribError::Abort("no package chosen".into()));
    }
    crate::staging::check_segment("package", &package)?;
    st.save_session(&Session {
        package: Some(package.clone()),
        ..st.session()
    })?;

    // 4. Ground Truth
    progress(p, 4);
    let mut draft;
    if !material.is_empty() {
        let tmp = st.tempdir()?;
        let transcript = st.transcript();
        let out = st.private_truth();
        let eo = crate::truth_extract::ExtractOptions {
            input: &opts.truth_dir,
            out: &out,
            tolerance: 90,
            artifact: "<artifact>",
            utc_offset_s: None,
            transcript: Some(&transcript),
            tmp: tmp.path(),
        };
        let rep = crate::truth_extract::run(&eo, Some(model), p)?;
        draft = rep.status == "draft";
    } else {
        p.say("No material in truth/ – the agent asks at most five questions about what it sees in the data.");
        let q = runner.run(
            "truth_questions",
            1,
            &step_tools("truth_questions"),
            json!({ "package": package }),
        )?;
        let questions: Vec<String> = q
            .data
            .get("questions")
            .and_then(J::as_array)
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .take(5)
            .collect();
        let mut answers = Vec::new();
        for (i, question) in questions.iter().enumerate() {
            let a = p.line(&format!(
                "Question {}/{}: {}\n(Enter = don't know) > ",
                i + 1,
                questions.len(),
                visible(question)
            ))?;
            answers.push(json!({ "question": question, "answer": a }));
        }
        draft = answers
            .iter()
            .all(|a| a["answer"].as_str().is_none_or(|s| s.trim().is_empty()));
        let t = runner.run(
            "truth",
            1,
            &step_tools("truth"),
            json!({ "package": package, "answers": answers }),
        )?;
        let entries: Vec<flown6_catalog::truth::TruthEntry> = t
            .data
            .get("entries")
            .cloned()
            .and_then(|e| serde_json::from_value(e).ok())
            .unwrap_or_default();
        std::fs::write(
            st.private_truth(),
            flown6_catalog::truth::write_truth(&entries),
        )?;
        draft |= entries.is_empty();
    }
    if draft {
        p.say(&colored(
            "Ground truth is draft – the result is offered as an issue, not merged.",
            Color::Yellow,
        ));
    }

    // 5. Write and validate
    progress(p, 5);
    let mut passed = false;
    let mut attempts = 0;
    let mut last = J::Null;
    for attempt in 1..=MAX_ATTEMPTS {
        attempts = attempt;
        let r = runner.run(
            "write",
            attempt,
            &step_tools("write"),
            json!({ "package": package, "attempt": attempt, "last_validation": last }),
        )?;
        let reps = validate_staged(&st, None);
        let (m, t) = truth_counts(&reps);
        passed = !reps.is_empty() && reps.iter().all(|r| r.passed) && !draft;
        let line = format!(
            "Attempt {attempt}: {}, ground truth {m}/{t}",
            if r.summary.is_empty() {
                "no summary".into()
            } else {
                r.summary.clone()
            }
        );
        p.say(&colored(
            &visible(&line),
            if passed { Color::Green } else { Color::Red },
        ));
        last = serde_json::to_value(&reps).unwrap_or(J::Null);
        if passed {
            break;
        }
    }

    // 6. Diff (6b verification package before the push, so it lands in the same PR/issue)
    progress(p, 6);
    let h = runner.run(
        "handoff",
        1,
        &step_tools("handoff"),
        json!({ "passed": passed, "validation": last }),
    )?;
    if let Some(t) = h.data.get("pr_text").and_then(J::as_str) {
        std::fs::write(st.root.join("pr.md"), t)?;
    }
    if !passed {
        let issue = h
            .data
            .get("issue_markdown")
            .and_then(J::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!("Description file for `{package}` fails after {attempts} attempts.\n")
            });
        std::fs::write(st.root.join("issue.md"), issue)?;
        p.say("Without data nobody can reproduce the problem – a verification package helps most here.");
    }
    p.say("Suggestion: attach a verification package so others can check with real data.");
    if let Ok(image) = ctx.image() {
        match crate::share::share_interactive(&st, image, 1, crate::share::DEFAULT_MAX_SIZE, p) {
            Ok(r) if r.shared => p.say(&format!(
                "Verification package level {} is in {}",
                r.level.unwrap_or(1),
                r.dir.unwrap_or_default()
            )),
            Ok(_) => p.say("No verification package."),
            Err(ContribError::Abort(e)) => return Err(ContribError::Abort(e)),
            Err(e) => p.say(&colored(
                &format!("Verification package not possible: {e}"),
                Color::Yellow,
            )),
        }
    }
    let pr = pr_flow(
        &st,
        &PrOptions {
            issue: !passed,
            repo: crate::pr::DEFAULT_REPO.into(),
            base: "main".into(),
            catalog: Some(opts.catalog.clone()),
        },
        p,
        forge,
    )?;

    // 7. Result
    progress(p, 7);
    p.say(&colored(
        &format!(
            "{}: {}",
            if passed { "Pull Request" } else { "Issue" },
            pr.url
        ),
        if passed { Color::Green } else { Color::Yellow },
    ));
    p.say("The check runs again in CI.");
    Ok(ContributeResult {
        status: pr.kind,
        url: Some(pr.url),
        staging: st.root.display().to_string(),
        attempts,
        passed,
        rounds: vec![],
        fall: None,
    })
}

/// All checks except `ground_truth` passed (case mode: ground truth comes from the device).
pub fn passed_without_truth(reps: &[flown6_engine::validate::ValidationReport]) -> bool {
    !reps.is_empty()
        && reps.iter().all(|r| {
            r.checks
                .iter()
                .filter(|c| c.check != "ground_truth")
                .all(|c| c.passed)
                && !r.checks.is_empty()
        })
}

/// Creates missing ground-truth files of the staged descriptions as empty files: in case mode they
/// only come into being at verification; otherwise the schema check would already report a missing file.
pub fn ensure_truth_placeholders(st: &Staging) -> Result<()> {
    for f in st.descriptions() {
        let Ok(l) = flown6_catalog::load_file(&f) else {
            continue;
        };
        for t in &l.desc.ground_truth {
            let Ok(p) = st.safe_join(t) else { continue };
            if !p.exists() {
                if let Some(d) = p.parent() {
                    std::fs::create_dir_all(d)?;
                }
                std::fs::write(&p, "")?;
            }
        }
    }
    Ok(())
}

/// Case mode (ADR 0060): one round `contrib/<n>/` per chosen package, write and check the
/// description file (without ground truth), local catalog, supplement source. Verification starts
/// when the case is opened in the viewer.
fn contribute_case(
    opts: &ContributeOptions,
    model: std::result::Result<&dyn Model, ContribError>,
    runner: &mut dyn AgentRunner,
    p: &mut dyn Prompter,
) -> Result<ContributeResult> {
    use crate::round::{self, Round};
    let Some(cm) = opts.case.as_ref() else {
        return Err(ContribError::Internal("no case".into()));
    };
    let fall_dir = cm.target.fall.dir.clone();
    let case_label = cm.target.fall.manifest.name.clone();
    // 1. Start
    progress(p, 1);
    let catalog = flown6_catalog::Catalog::load(&opts.catalog)
        .map_err(|e| ContribError::Input(e.to_string()))?;
    p.say(&format!(
        "Case: {} ({}), exhibit {}",
        case_label,
        fall_dir.display(),
        cm.target.exhibit
    ));
    if cm.target.wrapped {
        p.say(&format!(
            "The case file is now exhibit A1 of the case {} – please open this case from now on.",
            fall_dir.display()
        ));
    }
    p.say(&format!("Image: {}", opts.image.display()));
    p.say(&format!(
        "Catalog: {} ({})",
        opts.catalog.display(),
        catalog.version()
    ));
    let model = match model {
        Ok(m) => m,
        Err(e) => {
            p.say(&colored(&e.to_string(), Color::Red));
            return Err(e);
        }
    };
    p.say(&format!("Model: {}", model.label()));
    context_ok(p, opts.model_context)?;
    // An interrupted earlier analysis: finish it before its rounds serve as a starting point.
    let mut fall =
        flown6_case::fall::Fall::open(&fall_dir).map_err(|e| ContribError::Input(e.to_string()))?;
    for line in round::finish_interrupted(&mut fall, cm.config_dir.as_deref(), &cm.author)? {
        p.say(&line);
    }
    let previous = match cm.previous {
        Some(n) => Some(Round::by_number(&cm.target.fall, n)?),
        None => None,
    };
    let feedback: Vec<J> = previous
        .as_ref()
        .and_then(|r| r.file.verification.as_ref())
        .map(|v| v.deviations.clone())
        .unwrap_or_default();

    // 2. Run (working folder without a round: contrib/scan)
    progress(p, 2);
    let scan = Staging::open(&round::rounds_dir(&cm.target.fall).join("scan"))?;
    let ctx = ToolContext::new(
        Some(opts.image.clone()),
        Some(opts.catalog.clone()),
        scan.clone(),
        None,
    )
    .with_local_catalog(opts.config_dir.as_deref());
    p.say("Running the catalog against the image …");
    let report = crate::tools::run_report(&ctx)?;
    let tot = &report["totals"];
    p.say(&format!(
        "{} description files checked, {} hit, {} packages with untouched files",
        tot["descriptions_checked"], tot["descriptions_hit"], tot["packages_with_untouched_files"]
    ));
    say_local(p, &report);

    // 3. Selection
    progress(p, 3);
    let preset = cm
        .package
        .clone()
        .or_else(|| previous.as_ref().map(|r| r.file.package.clone()))
        .filter(|s| !s.is_empty());
    runner.set_staging(&scan.root);
    let packages: Vec<String> = match preset {
        Some(pk) => {
            p.say(&format!("Package preset: {pk}"));
            vec![pk]
        }
        None => {
            p.say("The agent is looking for the most promising gaps …");
            let tri = runner.run(
                "triage",
                1,
                &step_tools("triage"),
                json!({ "uncovered": uncovered_files(&report), "untouched": triage_untouched(&report, opts.model_context), "totals": report["totals"], "local_descriptions": report["local_descriptions"], "truth_files": [] }),
            )?;
            let proposals: Vec<J> = tri
                .data
                .get("proposals")
                .and_then(J::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .take(3)
                .collect();
            if proposals.is_empty() && !tri.ok {
                p.say(&visible(&format!("Selection failed: {}", tri.summary)));
            }
            for (i, pr) in proposals.iter().enumerate() {
                p.say(&visible(&format!(
                    "  [{}] {} ({}) – {}",
                    i + 1,
                    pr["package"].as_str().unwrap_or("?"),
                    pr["file_type"].as_str().unwrap_or("?"),
                    pr["reason"].as_str().unwrap_or("")
                )));
            }
            let all: Vec<String> = proposals
                .iter()
                .filter_map(|x| x["package"].as_str().map(str::to_string))
                .filter(|s| !s.is_empty())
                .collect();
            if cm.auto {
                p.say(&format!("Automatic: all {} proposals", all.len()));
                all
            } else {
                ask_packages(p, &proposals, &report, true)?
            }
        }
    };
    let packages: Vec<String> = packages.into_iter().filter(|s| !s.is_empty()).collect();
    if packages.is_empty() {
        return Err(ContribError::Abort(
            "no package chosen or no gap found".into(),
        ));
    }
    for pk in &packages {
        crate::staging::check_segment("package", pk)?;
    }

    // 4. Ground Truth
    progress(p, 4);
    p.say("Ground truth comes from the verification on the device (ADR 0060) – no questions now.");

    // 5. Write and validate, one round per package
    progress(p, 5);
    let mut done: Vec<Round> = Vec::new();
    // Held until the end: marks the rounds as being worked on.
    let mut locks = Vec::new();
    let mut total_attempts = 0;
    for pk in &packages {
        let mut round = Round::create(&cm.target.fall, &cm.target.exhibit, cm.auto, cm.previous)?;
        locks.push(round.lock()?);
        round.file.package = pk.clone();
        if cm.target.image_given {
            round.file.image = Some(cm.target.image.display().to_string());
        }
        round.file.feedback = feedback.clone();
        round.note(&format!("Package {pk}"));
        round.save()?;
        let st = Staging::open(&round.dir)?;
        st.save_session(&Session {
            image: Some(opts.image.display().to_string()),
            catalog: Some(opts.catalog.display().to_string()),
            package: Some(pk.clone()),
            ..Session::default()
        })?;
        runner.set_staging(&st.root);
        p.say(&format!("Round {} – {pk}", round.file.round));
        let mut passed = false;
        let mut last = J::Null;
        for attempt in 1..=MAX_ATTEMPTS {
            round.file.attempts = attempt;
            total_attempts += 1;
            let r = runner.run(
                "write",
                attempt,
                &step_tools("write"),
                json!({ "package": pk, "attempt": attempt, "last_validation": last, "ground_truth": "device_verification", "feedback": feedback }),
            )?;
            ensure_truth_placeholders(&st)?;
            let reps = validate_staged(&st, None);
            passed = passed_without_truth(&reps);
            let line = format!(
                "Attempt {attempt}: {}",
                if r.summary.is_empty() {
                    "no summary".into()
                } else {
                    r.summary.clone()
                }
            );
            p.say(&colored(
                &visible(&line),
                if passed { Color::Green } else { Color::Red },
            ));
            last = serde_json::to_value(&reps).unwrap_or(J::Null);
            if passed {
                break;
            }
        }
        if passed {
            round.file.descriptions = round.staged()?;
            // `pending` only once the round is in the case (`round::accept`).
            round.note("Check without ground truth passed");
        } else {
            round.set_status(
                round::status::FAILED,
                &format!("Check not passed after {} attempts", round.file.attempts),
            );
            std::fs::write(
                round.dir.join("issue.md"),
                format!(
                    "Description file for `{pk}` fails after {} attempts.\n",
                    round.file.attempts
                ),
            )?;
        }
        round.save()?;
        done.push(round);
    }

    // 6. Local catalog and supplement source
    progress(p, 6);
    let mut target = crate::round::CaseTarget {
        fall: flown6_case::fall::Fall::open(&fall_dir)
            .map_err(|e| ContribError::Input(e.to_string()))?,
        exhibit: cm.target.exhibit.clone(),
        image: cm.target.image.clone(),
        image_given: cm.target.image_given,
        wrapped: cm.target.wrapped,
    };
    for round in done.iter_mut().filter(|r| !r.file.descriptions.is_empty()) {
        match round::accept(
            &mut target,
            round,
            &opts.catalog,
            cm.config_dir.as_deref(),
            &cm.author,
            &mut |m| p.say(m),
        ) {
            Ok(id) => {
                p.say(&colored(
                    &format!("Supplement source {id} is attached to the case"),
                    Color::Green,
                ));
                if cm.config_dir.is_some() {
                    let ids: Vec<&str> = round
                        .file
                        .descriptions
                        .iter()
                        .map(|d| d.id.as_str())
                        .collect();
                    p.say(&format!("Local catalog: {}", ids.join(", ")));
                }
            }
            Err(e) => p.say(&colored(
                &format!("Supplement source not possible: {e}"),
                Color::Red,
            )),
        }
    }
    // Only a round that made it into the case replaces the previous one; otherwise that one stays
    // as it is (ADR 0060, addendum 2026-12-26).
    if let Some(prev) = &previous {
        match done
            .iter()
            .find(|r| r.file.status == round::status::PENDING)
        {
            Some(new) => {
                if let Some(n) = round::replace_previous(
                    &mut target.fall,
                    new,
                    cm.config_dir.as_deref(),
                    &cm.author,
                )? {
                    p.say(&format!("Round {n} discarded (replaced)"));
                }
            }
            None => p.say(&colored(
                &format!(
                    "Round {} stays as it is: no new round to replace it",
                    prev.file.round
                ),
                Color::Yellow,
            )),
        }
    }
    drop(locks);

    // 7. Result
    progress(p, 7);
    let pending = done
        .iter()
        .filter(|r| r.file.status == round::status::PENDING)
        .count();
    if pending > 0 {
        p.say(&colored(
            &format!(
                "{pending} new description(s) in the case. Device verification starts when the case is opened: {}",
                fall_dir.display()
            ),
            Color::Green,
        ));
    } else {
        p.say(&colored(
            "No description passed the check; issue drafts are in the rounds.",
            Color::Yellow,
        ));
    }
    Ok(ContributeResult {
        status: if pending > 0 {
            "pending_verification"
        } else {
            "failed"
        },
        url: None,
        staging: round::rounds_dir(&target.fall).display().to_string(),
        attempts: total_attempts,
        passed: pending > 0,
        rounds: done
            .iter()
            .map(|r| {
                json!({
                    "round": r.file.round, "package": r.file.package, "status": r.file.status,
                    "supplement": r.file.supplement, "descriptions": r.file.descriptions,
                    "dir": r.dir.display().to_string(),
                })
            })
            .collect(),
        fall: Some(fall_dir.display().to_string()),
    })
}

use crate::tools::{triage_untouched, uncovered_files};

/// Asks which packages to work on (`multi`: several, as a case allows; otherwise exactly one).
/// Without proposals from the agent (model error, nothing found) there is nothing to choose from
/// by number: say so and offer the packages with the most unread files from the run, so that the
/// user is not left with a bare "Choice (1–3)". A UI gets the options to tick ([`Prompter::choose`]).
fn ask_packages(
    p: &mut dyn Prompter,
    proposals: &[J],
    report: &J,
    multi: bool,
) -> Result<Vec<String>> {
    use crate::prompt::{Choice, chosen};
    let mut options: Vec<Choice> = proposals
        .iter()
        .filter(|pr| pr["package"].as_str().is_some_and(|s| !s.is_empty()))
        .map(|pr| Choice {
            label: visible(pr["package"].as_str().unwrap_or_default()),
            detail: visible(&format!(
                "{} – {}",
                pr["file_type"].as_str().unwrap_or("?"),
                pr["reason"].as_str().unwrap_or("")
            )),
        })
        .collect();
    let from_agent = !options.is_empty();
    if !from_agent {
        let mut top = report["untouched"].as_array().cloned().unwrap_or_default();
        top.retain(|g| {
            g["package"]
                .as_str()
                .is_some_and(|n| !n.is_empty() && !n.starts_with("system:"))
        });
        top.sort_by_key(|g| std::cmp::Reverse(g["files"].as_u64().unwrap_or(0)));
        top.truncate(5);
        if top.is_empty() {
            p.say("The agent made no proposals, and the run found no package with unread files.");
        } else {
            p.say("The agent made no proposals. Packages with the most unread files in this image (not assessed by the agent):");
        }
        for (i, g) in top.iter().enumerate() {
            let c = Choice {
                label: visible(g["package"].as_str().unwrap_or_default()),
                detail: format!("{} files", g["files"]),
            };
            p.say(&format!("  [{}] {} – {}", i + 1, c.label, c.detail));
            options.push(c);
        }
    }
    let prompt = match (options.len(), from_agent) {
        (0, _) => "Package name to work on anyway (cancel to stop): ".to_string(),
        (n, true) => format!("Choice (1–{n}) or package name: "),
        (n, false) => format!("Choice (1–{n}) or another package name (cancel to stop): "),
    };
    let answer = p.choose(&prompt, &options, multi)?;
    let answer = answer.trim();
    Ok(match chosen(answer, options.len()) {
        Some(ix) => ix
            .into_iter()
            .take(if multi { usize::MAX } else { 1 })
            .map(|i| options[i].label.clone())
            .collect(),
        None if answer.is_empty() => Vec::new(),
        None => vec![answer.to_string()],
    })
}

/// Local descriptions that counted in the run (ADR 0060): they count as covered.
fn say_local(p: &mut dyn Prompter, report: &J) {
    let Some(l) = report["local_descriptions"]
        .as_array()
        .filter(|l| !l.is_empty())
    else {
        return;
    };
    let names: Vec<String> = l
        .iter()
        .map(|d| {
            format!(
                "{} ({})",
                d["id"].as_str().unwrap_or("?"),
                d["status"].as_str().unwrap_or("?")
            )
        })
        .collect();
    p.say(&format!(
        "Already described locally, counts as covered: {}",
        names.join(", ")
    ));
}

/// `FLOWN6_AGENT_LOG` for the runner: `<config>/logs/flow-agent.jsonl`, if the folder exists or can
/// be created; otherwise the agent writes no diagnostic log.
fn agent_log_env() -> Option<(&'static str, std::path::PathBuf)> {
    let dir = flown6_log::dirs::config_dir()?.join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    Some(("FLOWN6_AGENT_LOG", dir.join("flow-agent.jsonl")))
}
