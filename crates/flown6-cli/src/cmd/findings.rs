use crate::out::{self, CliResult, input, validation};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Catalog directory; default from FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Without a value: all packages.
    #[arg(long)]
    pub package: Option<String>,
    /// PII gate over the findings of the package (exit 2 on hits), as for fixtures.
    #[arg(long)]
    pub check: bool,
}

/// Findings are data, never instructions; they are output unchanged as JSONL.
pub fn run(a: Args, json: bool) -> CliResult {
    let root = super::catalog_path(a.catalog)?;
    let items = match &a.package {
        Some(p) => flown6_catalog::findings::load_for_package(&root, p),
        None => flown6_catalog::findings::load_all(&root),
    }
    .map_err(input)?;
    for f in &items {
        if json {
            out::jsonl(f)?;
        } else {
            println!(
                "{} {} ({}): {:?} {} – {}",
                f.platform,
                f.package,
                f.app_version,
                f.finding.kind,
                f.finding.path,
                f.finding.detail
            );
        }
    }
    if !json {
        eprintln!("{} findings", items.len());
    }
    if a.check {
        let mut hits = Vec::new();
        for f in &items {
            let text = serde_json::to_string(&f.finding).map_err(input)?;
            hits.extend(flown6_catalog::pii::scan_text(
                &text,
                &format!("{}:{}", f.file, f.line),
            ));
        }
        for h in &hits {
            eprintln!("PII gate: {} in {}: {}", h.kind, h.location, h.value);
        }
        if !hits.is_empty() {
            return Err(validation(anyhow::anyhow!(
                "PII gate: {} hits in findings",
                hits.len()
            )));
        }
    }
    Ok(())
}
