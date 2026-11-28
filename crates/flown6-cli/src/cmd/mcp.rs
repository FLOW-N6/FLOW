//! `flowN6 mcp [--image <path>] [--catalog <dir>] [--staging <dir>] [--truth <dir>]`: MCP server over
//! stdio with exactly the agent tools from section 9. stdout belongs to the protocol.

use crate::out::{CliError, CliResult, input};
use flown6_contrib::ContribError;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Image the agent tools read (only read).
    #[arg(long)]
    pub image: Option<PathBuf>,
    /// Catalog directory; default from FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Working directory of the agent (the only place it writes); default `staging/` next to the image.
    #[arg(long)]
    pub staging: Option<PathBuf>,
    /// Ground truth material; default `truth/` next to the image.
    #[arg(long)]
    pub truth: Option<PathBuf>,
    /// Config folder with the local catalog (ADR 0060): what is already described locally counts
    /// as covered in the run report.
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
}

/// Error class of the contribution layer → exit code of the CLI contract.
pub fn contrib_error(e: ContribError) -> CliError {
    match e {
        ContribError::Input(_) => crate::out::input(e),
        ContribError::Validation(_) => crate::out::validation(e),
        ContribError::Abort(_) => crate::out::abort(e),
        ContribError::Internal(_) => crate::out::internal(e),
    }
}

/// Default directories next to the image (`staging/`, `truth/`).
pub fn beside_image(image: Option<&PathBuf>, name: &str) -> Option<PathBuf> {
    let img = image?;
    let abs = std::fs::canonicalize(img).ok()?;
    Some(abs.parent()?.join(name))
}

pub fn run(a: Args, _json: bool) -> CliResult {
    let catalog = a.catalog.or_else(crate::env_catalog);
    let staging = a
        .staging
        .clone()
        .or_else(|| beside_image(a.image.as_ref(), "staging"))
        .ok_or_else(|| input(anyhow::anyhow!("--staging missing (or specify --image)")))?;
    let truth = a
        .truth
        .clone()
        .or_else(|| beside_image(a.image.as_ref(), "truth"));
    let st = flown6_contrib::staging::Staging::open(&staging).map_err(contrib_error)?;
    let ctx = flown6_contrib::tools::ToolContext::new(a.image, catalog, st, truth)
        .with_local_catalog(a.config_dir.as_deref());
    let stdin = std::io::stdin();
    let mut server = flown6_contrib::mcp::Server::new(ctx, stdin.lock(), std::io::stdout());
    server.serve().map_err(contrib_error)
}
