use crate::out::{self, CliResult};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Catalog whose version is shown; default from FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
}

#[derive(serde::Serialize)]
struct Version {
    engine: &'static str,
    /// Git commit the program was built from (`+dirty` for a modified tree), or `unknown`.
    engine_build: &'static str,
    description_schema: u32,
    /// Catalog level this engine reads (ADR 0078).
    catalog_level: u32,
    case_schema: u32,
    catalog: Option<CatalogVersion>,
}

#[derive(serde::Serialize)]
struct CatalogVersion {
    path: String,
    version: String,
    content_hash: String,
    descriptions: usize,
    /// Description files skipped because they need a newer FLOW (ADR 0078).
    skipped: Vec<String>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let catalog = match a.catalog.or_else(crate::env_catalog) {
        Some(root) => {
            let c = super::load_catalog(&root)?;
            Some(CatalogVersion {
                path: root.display().to_string(),
                version: c.version(),
                content_hash: c.content_hash(),
                descriptions: c.descriptions.len(),
                skipped: c.skipped.iter().map(|s| s.id.clone()).collect(),
            })
        }
        None => None,
    };
    let v = Version {
        engine: flown6_engine::ENGINE_VERSION,
        engine_build: flown6_engine::ENGINE_BUILD,
        description_schema: flown6_catalog::SCHEMA_VERSION,
        catalog_level: flown6_catalog::CATALOG_LEVEL,
        case_schema: flown6_case::SCHEMA_VERSION,
        catalog,
    };
    if json {
        return out::json("version", &v);
    }
    println!("flowN6 {} (build {})", v.engine, v.engine_build);
    println!(
        "Description file schema v{}, catalog level {}, case file schema v{}",
        v.description_schema, v.catalog_level, v.case_schema
    );
    if let Some(c) = &v.catalog {
        println!(
            "Catalog {}: {} ({} description files)",
            c.path, c.version, c.descriptions
        );
        if !c.skipped.is_empty() {
            println!("Skipped (need a newer FLOW): {}", c.skipped.join(", "));
        }
    }
    Ok(())
}
