use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Case file.
    pub case: PathBuf,
    /// The image the case file was created from (`run --image`, recorded in `run.json`); media
    /// are copied from it and re-hashed, so another image yields nothing.
    #[arg(long)]
    pub image: PathBuf,
    /// Media store; default `<case>.media/` next to the case file.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Largest file that is copied (e.g. 50M); `all` = no limit.
    #[arg(long, default_value = "50M")]
    pub max_size: String,
    /// Catalog for embedded media (blob in a DB); default FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let max = super::parse_size_or_all(&a.max_size)
        .map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!(e))
        })?
        .unwrap_or(u64::MAX);
    let store = a
        .out
        .unwrap_or_else(|| flown6_case::store::default_store(&a.case));
    // The media store never goes into the evidence.
    super::check_not_evidence(&a.image, &store, "--out")?;
    let image = super::open_image(&a.image)?;
    let catalog = a.catalog.or_else(crate::env_catalog);
    let s = flown6_engine::media_store::extract_media(
        &a.case,
        image.as_ref(),
        &store,
        max,
        catalog.as_deref(),
        &mut |m| out::progress(m),
    )
    .map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!(e))
    })?;
    // Not a single medium in the image (or all with a different hash): almost always the wrong
    // image for this case – say so instead of a quiet "0 copied".
    let nothing_found = s.missing > 0 && s.copied == 0 && s.already_present == 0;
    if json {
        out::json("extract", &s)?;
    } else {
        println!(
            "{} copied, {} present, {} too large, {} not found → {}",
            s.copied, s.already_present, s.skipped_too_large, s.missing, s.store
        );
    }
    if nothing_found {
        let recorded = recorded_image(&a.case)
            .map(|p| format!(" (the case was created from {p})"))
            .unwrap_or_default();
        return Err(input(anyhow::anyhow!(
            "none of the {} media was found in {} with its recorded hash: the image does not seem to belong to this case{recorded}",
            s.missing,
            a.image.display()
        )));
    }
    Ok(())
}

/// Image path recorded in the run report of the case file (`run.json` or `<name>.run.json`; a
/// report of another case file in the same folder does not count).
fn recorded_image(case: &std::path::Path) -> Option<String> {
    flown6_case::store::run_report_of(case)?.image_path()
}
