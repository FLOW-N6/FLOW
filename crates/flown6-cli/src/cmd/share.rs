//! `flowN6 share --staging <dir> --level 1|2 [--max-size 100M]`: build a verification package, show its
//! contents, ask (interactive; no input → cancel, exit 3). Enter = do not share.

use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Working directory of the contribution (`staging/`, with `session.json`).
    #[arg(long)]
    pub staging: PathBuf,
    /// 1 = redacted, 2 = raw (test device only, declaration + second confirmation).
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=2))]
    pub level: u8,
    /// Largest file that goes into the package (e.g. 100M).
    #[arg(long, default_value = "100M")]
    pub max_size: String,
    /// Image; default from `staging/session.json`.
    #[arg(long)]
    pub image: Option<PathBuf>,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let max = super::parse_size(&a.max_size).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!(e))
    })?;
    let st = flown6_contrib::staging::Staging::existing(&a.staging)
        .map_err(super::mcp::contrib_error)?;
    let image_path = a
        .image
        .or_else(|| st.session().image.map(PathBuf::from))
        .ok_or_else(|| {
            input(anyhow::anyhow!(
                "--image missing (and {} names none)",
                a.staging.join("session.json").display()
            ))
        })?;
    let image = super::open_image(&image_path)?;
    let mut p = flown6_contrib::prompt::StdPrompter;
    let r = flown6_contrib::share::share_interactive(&st, image.as_ref(), a.level, max, &mut p)
        .map_err(super::mcp::contrib_error)?;
    if json {
        return out::json("share", &r);
    }
    match &r.dir {
        Some(d) if r.shared => println!(
            "Verification package level {} ({} bytes) → {d}",
            r.level.unwrap_or(1),
            r.total_size
        ),
        _ => println!("Not shared."),
    }
    Ok(())
}
