//! `flowN6 pr --staging <dir> [--issue]` (rule 5): show the diff, wait for a literal `yes`, then
//! push to a fork branch via the user's GitHub CLI and create a PR or issue.
//! Deliberately without `--yes` and without an environment variable bypass.

use crate::out::{self, CliResult};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Working directory of the contribution (`staging/`).
    #[arg(long)]
    pub staging: PathBuf,
    /// Open staging/issue.md as an issue (after the same diff confirmation).
    #[arg(long)]
    pub issue: bool,
    /// Upstream repository (owner/name).
    #[arg(long, default_value = flown6_contrib::pr::DEFAULT_REPO)]
    pub repo: String,
    /// Branch the pull request targets.
    #[arg(long, default_value = "main")]
    pub base: String,
    /// Catalog for the diff against existing files; default from staging/session.json.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// `json`: dialog as JSON lines (UI, ADR 0060); the literal `yes` is still required.
    #[arg(long, value_enum, default_value = "terminal")]
    pub ui: super::contribute::Ui,
    /// Config folder (local catalog, ADR 0060); default as in FLOW.
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let staging_dir = a.staging.clone();
    let config_dir = a.config_dir.clone();
    let st = flown6_contrib::staging::Staging::existing(&a.staging)
        .map_err(super::mcp::contrib_error)?;
    // Analysis round in the case (ADR 0060): a pull request only after device verification, otherwise
    // only as an issue (draft). The viewer checks this too; here it applies to every call.
    if !a.issue && staging_dir.join(flown6_contrib::round::FILE).is_file() {
        use flown6_contrib::round::{Round, status};
        let rd = Round::open(&staging_dir).map_err(super::mcp::contrib_error)?;
        if !matches!(rd.file.status.as_str(), status::VERIFIED | status::SHARED) {
            return Err(crate::out::validation(anyhow::anyhow!(
                "Round {} has status `{}`: a pull request is only possible after device verification (status `verified`); otherwise `flowN6 pr --issue`",
                rd.file.round,
                rd.file.status
            )));
        }
    }
    let catalog = a
        .catalog
        .or_else(|| st.session().catalog.map(PathBuf::from));
    let opts = flown6_contrib::pr::PrOptions {
        issue: a.issue,
        repo: a.repo,
        base: a.base,
        catalog,
    };
    let mut runner = flown6_contrib::pr::SystemRunner;
    if a.ui == super::contribute::Ui::Json {
        use flown6_contrib::prompt::JsonPrompter;
        let r = flown6_contrib::pr::pr_flow(&st, &opts, &mut JsonPrompter, &mut runner)
            .map_err(super::mcp::contrib_error)?;
        mark_round(&staging_dir, config_dir, &r);
        JsonPrompter::emit(&serde_json::json!({ "t": "result", "result": r }));
        return Ok(());
    }
    let mut p = flown6_contrib::prompt::StdPrompter;
    let r = flown6_contrib::pr::pr_flow(&st, &opts, &mut p, &mut runner)
        .map_err(super::mcp::contrib_error)?;
    mark_round(&staging_dir, config_dir, &r);
    if json {
        return out::json("pr", &r);
    }
    println!(
        "{}: {}",
        if r.kind == "pr" {
            "Pull Request"
        } else {
            "Issue"
        },
        r.url
    );
    eprintln!("The check runs again in CI.");
    Ok(())
}

/// Analysis round in the case (ADR 0060): after a pull request it and its local description are
/// set to "shared"; after an issue the status stays, the log records the link.
fn mark_round(
    staging: &std::path::Path,
    config_dir: Option<PathBuf>,
    r: &flown6_contrib::pr::PrResult,
) {
    use flown6_contrib::round;
    if !staging.join(round::FILE).is_file() {
        return;
    }
    let mut rd = match round::Round::open(staging) {
        Ok(rd) => rd,
        Err(e) => {
            eprintln!("Note: round not readable: {e}");
            return;
        }
    };
    if r.kind == "pr" {
        rd.set_status(round::status::SHARED, &format!("Pull Request {}", r.url));
    } else {
        rd.note(&format!("Issue {}", r.url));
    }
    if let Err(e) = rd.save() {
        eprintln!("Note: round not saved: {e}");
    }
    if r.kind != "pr" {
        return;
    }
    let cfg = config_dir
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()));
    if let Some(cfg) = cfg
        && let Err(e) = round::update_local(&cfg, &rd, Some(flown6_catalog::local::status::SHARED))
    {
        eprintln!("Note: local catalog not updated: {e}");
    }
}
