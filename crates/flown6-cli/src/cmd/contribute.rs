//! `flowN6 contribute --image <path> --catalog <dir>`: guided mode (interactive, seven steps).
//!
//! `--ui json` is for the start page ("Analysis"): output and questions as JSON lines on stdout,
//! answers line by line on stdin, at the end `{"t":"result",…}`. `--net` limits what the agent
//! may reach (ADR 0007).

use crate::out::{self, CliResult, input};
use flown6_contrib::model::NetLevel;
use flown6_contrib::staging::strip_verbatim;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Ui {
    Terminal,
    Json,
}

#[derive(clap::Args)]
pub struct Args {
    /// Image; with `--case` it comes from the case – pass it in addition only if the image is no
    /// longer where the case records it (moved, or the case was passed on without it).
    #[arg(long, required_unless_present = "case")]
    pub image: Option<PathBuf>,
    /// Existing case (folder, fall.json or a single case file, which then becomes a case):
    /// ground truth from device verification, local catalog, supplement source (ADR 0060).
    #[arg(long)]
    pub case: Option<PathBuf>,
    /// Exhibit in the case (required if there are several).
    #[arg(long, requires = "case")]
    pub exhibit: Option<String>,
    /// Without questions: all suggestions, result stored in the case; verification starts when
    /// the case is opened in the viewer.
    #[arg(long, requires = "case")]
    pub auto: bool,
    /// Preset the package (skips the selection).
    #[arg(long, requires = "case")]
    pub package: Option<String>,
    /// New analysis round for round N (after a deviation in verification); discards round N.
    #[arg(long, requires = "case")]
    pub previous: Option<u32>,
    /// Config folder with `catalog-local.json` (default as in FLOW Explore).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Catalog directory; default from FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Default `staging/` next to the image.
    #[arg(long)]
    pub staging: Option<PathBuf>,
    /// Ground truth material; default `truth/` next to the image.
    #[arg(long)]
    pub truth: Option<PathBuf>,
    /// Directory `agent/` (prompts, runner); default `<catalog>/../agent`.
    #[arg(long, hide = true)]
    pub agent_dir: Option<PathBuf>,
    /// Runner command (default `node <agent>/runner/run-step.ts`), e.g. for the OpenCode base or tests.
    #[arg(long, hide = true)]
    pub agent_runner: Option<String>,
    /// What the agent may reach: `local` (localhost only), `model` (plus the host of the model).
    #[arg(long, default_value = "model")]
    pub net: NetLevel,
    /// `json`: dialog as JSON lines (for the UI).
    #[arg(long, value_enum, default_value = "terminal")]
    pub ui: Ui,
}

/// Runner command: bundled agent (portable app: `agent/node[.exe]` + `agent/runner/run-step.mjs`),
/// otherwise the TypeScript runner from the repo with the `node` in PATH.
fn default_runner(agent_dir: &Path) -> Vec<String> {
    let bundle = agent_dir.join("runner").join("run-step.mjs");
    if bundle.is_file() {
        let node = agent_dir.join(if cfg!(windows) { "node.exe" } else { "node" });
        let node = if node.is_file() {
            node.display().to_string()
        } else {
            "node".into()
        };
        return vec![node, bundle.display().to_string()];
    }
    vec![
        "node".into(),
        agent_dir
            .join("runner")
            .join("run-step.ts")
            .display()
            .to_string(),
    ]
}

pub fn run(a: Args, json: bool) -> CliResult {
    let catalog = super::catalog_path(a.catalog)?;
    // Without the Windows prefix `\\?\`: these paths reach Node, which does not accept it.
    let catalog = std::fs::canonicalize(&catalog)
        .map(strip_verbatim)
        .map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!("Catalog {}: {e}", catalog.display()))
        })?;
    let author = author();
    let target = match &a.case {
        Some(c) => Some(
            flown6_contrib::round::resolve_case_with(
                c,
                a.exhibit.as_deref(),
                &author,
                a.image.as_deref(),
            )
            .map_err(super::mcp::contrib_error)?,
        ),
        None => None,
    };
    let image_arg = match (&target, &a.image) {
        (Some(t), _) => t.image.clone(),
        (None, Some(i)) => i.clone(),
        (None, None) => return Err(input(anyhow::anyhow!("--image or --case missing"))),
    };
    let image = std::fs::canonicalize(&image_arg)
        .map(strip_verbatim)
        .map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!("Image {}: {e}", image_arg.display()))
        })?;
    let staging = match &target {
        Some(t) => Some(flown6_contrib::round::rounds_dir(&t.fall).join("scan")),
        None => a.staging.clone(),
    };
    let truth_default = match &target {
        Some(t) => Some(flown6_contrib::round::rounds_dir(&t.fall).join("truth")),
        None => a.truth.clone(),
    };
    let staging = staging
        .or_else(|| super::mcp::beside_image(Some(&image), "staging"))
        .ok_or_else(|| input(anyhow::anyhow!("--staging missing")))?;
    let truth = truth_default
        .or_else(|| super::mcp::beside_image(Some(&image), "truth"))
        .ok_or_else(|| input(anyhow::anyhow!("--truth missing")))?;
    let agent_dir = a
        .agent_dir
        .or_else(|| catalog.parent().map(|p| p.join("agent")))
        .ok_or_else(|| input(anyhow::anyhow!("--agent-dir missing")))?;
    let command: Vec<String> = match a.agent_runner {
        Some(c) => c.split_whitespace().map(str::to_string).collect(),
        None => default_runner(&agent_dir),
    };
    let model = flown6_contrib::model::ModelConfig::from_env();
    // If the model is outside the network level, step 1 ends as without a model.
    let hosts = model.as_ref().ok().map(|m| m.allowed_hosts(a.net));
    let net_hosts = match &hosts {
        Some(Ok(h)) => h.join(","),
        _ => String::new(),
    };
    // A model on this machine (level `local`, or `model` with a loopback model): the runner is
    // isolated so that its only way out is the model's port – a network namespace on Linux, a
    // sandbox profile on macOS (ADR 0081).
    // `FLOWN6_NET_SANDBOX=0` switches it off for troubleshooting.
    let sandbox = match (&model, &hosts) {
        (Ok(m), Some(Ok(h)))
            if h.is_empty() && std::env::var("FLOWN6_NET_SANDBOX").as_deref() != Ok("0") =>
        {
            flown6_contrib::sandbox::host_port(&m.base_url)
        }
        _ => None,
    };
    let config_dir = a
        .config_dir
        .clone()
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()));
    let st = flown6_contrib::staging::Staging::open(&staging).map_err(super::mcp::contrib_error)?;
    let exe = std::env::current_exe().map_err(input)?;
    let mut runner = flown6_contrib::contribute::ProcessRunner {
        command,
        prompt_dir: agent_dir.join("prompts"),
        mcp_command: exe.display().to_string(),
        mcp_args: vec![
            "mcp".into(),
            "--image".into(),
            image.display().to_string(),
            "--catalog".into(),
            catalog.display().to_string(),
            "--staging".into(),
            st.root.display().to_string(),
            "--truth".into(),
            truth.display().to_string(),
        ]
        .into_iter()
        .chain(
            config_dir
                .iter()
                .flat_map(|c| ["--config-dir".to_string(), c.display().to_string()]),
        )
        .collect(),
        transcript: st.transcript(),
        env: vec![
            ("FLOWN6_NET".into(), a.net.as_str().into()),
            ("FLOWN6_NET_HOSTS".into(), net_hosts),
        ],
        sandbox,
        sandbox_said: false,
    };
    // Asked only when the model lies within the network level; the runner sizes its budgets by it.
    let model_context = match (&model, &hosts) {
        (Ok(m), Some(Ok(_))) => m.context_window(),
        _ => None,
    };
    if let Some(n) = model_context {
        runner
            .env
            .push(("FLOWN6_MODEL_CONTEXT".into(), n.to_string()));
    }
    let model_ref = match (&model, hosts) {
        (Err(e), _) => Err(flown6_contrib::ContribError::Input(e.to_string())),
        (Ok(_), Some(Err(e))) => Err(e),
        (Ok(m), _) => Ok(m as &dyn flown6_contrib::model::Model),
    };
    let opts = flown6_contrib::contribute::ContributeOptions {
        image,
        catalog,
        staging: st.root.clone(),
        truth_dir: truth,
        case: target.map(|t| flown6_contrib::contribute::CaseMode {
            target: t,
            auto: a.auto,
            package: a.package.clone(),
            config_dir: config_dir.clone(),
            author,
            previous: a.previous,
        }),
        config_dir,
        model_context,
    };
    let mut forge = flown6_contrib::pr::SystemRunner;
    if a.ui == Ui::Json {
        use flown6_contrib::prompt::JsonPrompter;
        JsonPrompter::emit(
            &serde_json::json!({ "t": "net", "level": a.net.as_str(), "hosts": runner.env[1].1.split(',').filter(|h| !h.is_empty()).collect::<Vec<_>>() }),
        );
        let r = flown6_contrib::contribute::contribute(
            &opts,
            model_ref,
            &mut runner,
            &mut JsonPrompter,
            &mut forge,
        )
        .map_err(super::mcp::contrib_error)?;
        JsonPrompter::emit(&serde_json::json!({ "t": "result", "result": r }));
        return Ok(());
    }
    let r = if a.auto {
        // Without questions: stdin is never read.
        let mut p = AutoPrompter;
        flown6_contrib::contribute::contribute(&opts, model_ref, &mut runner, &mut p, &mut forge)
    } else {
        let mut p = flown6_contrib::prompt::StdPrompter;
        flown6_contrib::contribute::contribute(&opts, model_ref, &mut runner, &mut p, &mut forge)
    }
    .map_err(super::mcp::contrib_error)?;
    if json {
        return out::json("contribute", &r);
    }
    match (&r.url, &r.fall) {
        (Some(u), _) => println!("{u}"),
        (None, Some(f)) => println!("{f}"),
        _ => {}
    }
    Ok(())
}

/// Who appears in the log: the system user name.
pub fn author() -> String {
    super::author_or(None, "FLOW Identify")
}

/// `--auto`: output on stderr, every question is an error (there must be none).
struct AutoPrompter;

impl flown6_contrib::prompt::Prompter for AutoPrompter {
    fn say(&mut self, text: &str) {
        eprintln!("{text}");
    }
    fn line(&mut self, prompt: &str) -> flown6_contrib::Result<String> {
        Err(flown6_contrib::ContribError::Abort(format!(
            "--auto: unexpected question “{}”",
            prompt.trim()
        )))
    }
}
