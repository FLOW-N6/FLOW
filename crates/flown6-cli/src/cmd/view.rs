use crate::out::{CliResult, input, internal};
use std::path::PathBuf;

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum App {
    /// FLOW Explore: open and view cases.
    Viewer,
    /// Run the catalog over an image, new case.
    Processing,
    /// FLOW Identify: agentic artifact search (like `flowN6 contribute`).
    Agent,
    /// FLOW: dashboard with cases, runs and the other programs.
    Flow,
    /// Create a disk image (E01, AFF4, raw) with repair, verification and pipeline.
    Imager,
}

#[derive(clap::Args)]
pub struct Args {
    /// Case file (case.db) or case folder with `fall.json` (several exhibits); never
    /// written, notes go to case.notes.db or fall.notes.db.
    /// Without a value: case selection with the recently opened cases.
    pub case: Option<PathBuf>,
    /// Which program runs in the browser.
    #[arg(long, value_enum, default_value = "viewer")]
    pub app: App,
    /// Fixed port; otherwise a free one. The page is only ever bound to 127.0.0.1 (with
    /// `--app flow`, network mode shared in FLOW also listens in the LAN; a notice says so).
    #[arg(long)]
    pub port: Option<u16>,
    /// Do not open the browser.
    #[arg(long)]
    pub no_open: bool,
    /// Image for the raw data in the "Source" tab and as a second media source.
    #[arg(long)]
    pub image: Option<PathBuf>,
    /// Catalog (only for raw data from binary sources); default FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Hash set (SHA-256/MD5 per line); hits can never be shown.
    #[arg(long)]
    pub hashset: Option<PathBuf>,
    /// Case folder: rebuild an existing case index that no longer matches (other version,
    /// changed exhibit). Without it the viewer refuses, since this takes hours for large cases.
    #[arg(long)]
    pub rebuild_index: bool,
    /// Memory in MiB for the caches of all open cases together. Default (or 0): from the
    /// machine's memory, or `memoryBudgetMiB` in flown6-defaults.json.
    #[arg(long, value_name = "MIB")]
    pub memory_budget_mib: Option<u64>,
    /// Cases held open at the same time. Default (or 0): from the memory budget, or
    /// `maxOpenCases` in flown6-defaults.json.
    #[arg(long, value_name = "N")]
    pub max_open_cases: Option<usize>,
    /// Threads of one vector search (embeddings). Default (or 0): from the cores, or
    /// `vectorSearchThreads` in flown6-defaults.json.
    #[arg(long, value_name = "N")]
    pub vector_threads: Option<usize>,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

pub fn run(a: Args, json: bool) -> CliResult {
    if let Some(case) = a
        .case
        .as_ref()
        .filter(|c| !c.is_file() && !flown6_case::fall::is_fall(c))
    {
        return Err(input(anyhow::anyhow!(
            "Case file not found: {}",
            case.display()
        )));
    }
    let app = match a.app {
        App::Viewer => flown6_view::App::Viewer,
        App::Processing => flown6_view::App::Processing,
        App::Agent => flown6_view::App::Analyse,
        App::Flow => flown6_view::App::Flow,
        App::Imager => flown6_view::App::Imager,
    };
    if app != flown6_view::App::Viewer && a.case.is_some() {
        return Err(input(anyhow::anyhow!(
            "A case file belongs to FLOW Explore (without --app)."
        )));
    }
    let mut opts = flown6_view::ViewOptions::new(a.case.unwrap_or_default());
    opts.keys = super::keys();
    opts.app = app;
    opts.port = a.port;
    opts.no_open = a.no_open;
    opts.image = a.image;
    opts.catalog = a.catalog.or_else(crate::env_catalog);
    opts.hashset = a.hashset;
    opts.rebuild_index = a.rebuild_index;
    opts.memory = flown6_view::budget::Config {
        memory_budget_mib: a.memory_budget_mib,
        max_open_cases: a.max_open_cases,
        vector_threads: a.vector_threads,
    };
    // FLOW listens in the LAN as well when network mode with sharing is saved (FLOW settings or
    // `flowN6 node --persist`): say so where it cannot be missed (ADR 0034 addendum 2026-11-27).
    let lan = (app == flown6_view::App::Flow)
        .then(|| flown6_view::net::lan_sharing(&opts))
        .flatten();
    flown6_view::serve_with(opts, |url| {
        if json {
            println!("{}", serde_json::json!({ "url": url, "lanSharing": lan, "flown6_json": { "version": crate::out::JSON_VERSION, "kind": "view" } }));
        } else {
            println!("{}: {url}  (Ctrl+C to stop)", app.title());
            if let Some(l) = &lan {
                println!("{}", lan_notice(l));
            }
        }
    })
    .map_err(|e| { flown6_log::report_any!(e); match e {
        flown6_view::ViewError::Input(m) | flown6_view::ViewError::Image(m) => input(anyhow::anyhow!(m)),
        flown6_view::ViewError::Case(e) => input(e),
        other => internal(other),
    } })
}

/// The notice of `view --app flow` while this computer is shared in the LAN.
fn lan_notice(l: &serde_json::Value) -> String {
    let mut s = format!(
        "NOTE: LAN sharing is on – this computer also listens on 0.0.0.0:{} for paired orchestrators (network mode, saved in FLOW or by `flowN6 node --persist`).",
        l["nodePort"]
    );
    if let Some(p) = l["browserPort"].as_u64() {
        s.push_str(&format!(
            " Browser access to its cases listens on 0.0.0.0:{p}."
        ));
    }
    s.push_str(" Switch it off in FLOW: Settings › Network mode.");
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_lan_notice_names_the_ports() {
        let n = super::lan_notice(&serde_json::json!({ "nodePort": 7346, "browserPort": null }));
        assert!(n.contains("0.0.0.0:7346") && !n.contains("Browser"), "{n}");
        let n = super::lan_notice(&serde_json::json!({ "nodePort": 7346, "browserPort": 7347 }));
        assert!(n.contains("0.0.0.0:7347"), "{n}");
    }
}
