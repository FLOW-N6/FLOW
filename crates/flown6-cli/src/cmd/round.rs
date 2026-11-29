//! `flowN6 round`: analysis rounds of a case (ADR 0060) – list, accept the result of device
//! verification, discard. FLOW Explore calls `apply` and `reject` as a child process (the viewer
//! does not depend on `flown6-contrib`, ADR 0007).

use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Sub,
}

#[derive(clap::Subcommand)]
pub enum Sub {
    /// Rounds of the case with status, package and supplement source.
    List(Common),
    /// Accept `contrib/<n>/private/verification.json`: verified → ground truth, fixture,
    /// check, PR text; deviation or "not possible" → status.
    Apply(One),
    /// Discard a round: detach the supplement source, remove local descriptions.
    Reject(Reject),
}

#[derive(clap::Args)]
pub struct Common {
    /// Case folder or fall.json.
    #[arg(long)]
    pub case: PathBuf,
    /// Config folder with `catalog-local.json` (default as in FLOW Explore).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct One {
    #[command(flatten)]
    pub common: Common,
    /// Number of the round (see `flowN6 round list`).
    #[arg(long)]
    pub round: u32,
}

#[derive(clap::Args)]
pub struct Reject {
    #[command(flatten)]
    pub one: One,
    /// Reason for the log.
    #[arg(long, default_value = "cancelled")]
    pub reason: String,
}

fn config(c: &Common) -> Option<PathBuf> {
    c.config_dir
        .clone()
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()))
}

fn open_fall(c: &Common) -> Result<flown6_case::fall::Fall, crate::out::CliError> {
    flown6_case::fall::Fall::open(&c.case).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!("{e}"))
    })
}

pub fn run(a: Args, json: bool) -> CliResult {
    use flown6_contrib::round::{self, Round};
    let err = super::mcp::contrib_error;
    match a.command {
        Sub::List(c) => {
            let fall = open_fall(&c)?;
            let rounds: Vec<_> = round::list(&fall).into_iter().map(|r| r.file).collect();
            if json {
                // A list: JSONL, one round per line (CLI contract).
                for r in &rounds {
                    out::jsonl(r)?;
                }
                return Ok(());
            }
            if rounds.is_empty() {
                out::progress("No analysis rounds in this case");
            }
            for r in rounds {
                println!(
                    "{:>3}  {:<13} {:<30} {}",
                    r.round,
                    r.status,
                    r.package,
                    r.supplement.unwrap_or_default()
                );
            }
            Ok(())
        }
        Sub::Apply(o) => {
            let fall = open_fall(&o.common)?;
            let mut r = Round::by_number(&fall, o.round).map_err(err)?;
            let author = super::contribute::author();
            // The image the round was made from, if that was not the one recorded in the case.
            let image = r.file.image.clone().map(std::path::PathBuf::from);
            let target = round::resolve_case_with(
                &o.common.case,
                Some(&r.file.exhibit),
                &author,
                image.as_deref(),
            )
            .map_err(err)?;
            let cfg = config(&o.common);
            let v = round::apply_verification(&target, &mut r, cfg.as_deref()).map_err(err)?;
            if json {
                return out::json("round", &v);
            }
            println!("Round {}: {}", o.round, r.file.status);
            Ok(())
        }
        Sub::Reject(x) => {
            let o = x.one;
            let mut fall = open_fall(&o.common)?;
            let mut r = Round::by_number(&fall, o.round).map_err(err)?;
            let author = super::contribute::author();
            let cfg = config(&o.common);
            round::reject(&mut fall, &mut r, cfg.as_deref(), &author, &x.reason).map_err(err)?;
            if json {
                return out::json("round", &r.file);
            }
            println!("Round {} discarded", o.round);
            Ok(())
        }
    }
}
