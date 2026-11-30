//! `flowN6 importer list|test` (ADR 0089): own importers – where FLOW looks for them, which it
//! loads, and a quick test of one importer against an example file or folder.

use crate::out::{self, CliResult, input};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub cmd: Sub,
}

#[derive(clap::Subcommand)]
pub enum Sub {
    /// Show the importer folders and the importers FLOW loads from them (and why not).
    List {
        /// Configuration folder (default as in FLOW Explore).
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
    /// Run one importer against an example file or folder and show the rows it yields.
    Test {
        /// The importer (`.yaml`).
        importer: PathBuf,
        /// Example data: a file, or a folder that is searched like an image.
        data: PathBuf,
        /// Rows to show.
        #[arg(short = 'n', default_value_t = 10)]
        n: usize,
    },
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.cmd {
        Sub::List { config_dir } => list(config_dir, json),
        Sub::Test { importer, data, n } => test(&importer, &data, n, json),
    }
}

fn candidates(config_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(d) = exe.parent()
    {
        v.push(d.join(flown6_catalog::importers::DIR));
    }
    if let Some(c) = config_dir {
        v.push(c.join(flown6_catalog::importers::DIR));
    }
    if let Some(e) = std::env::var_os(flown6_catalog::importers::ENV) {
        v.extend(std::env::split_paths(&e));
    }
    v
}

fn list(config_dir: Option<PathBuf>, json: bool) -> CliResult {
    let cfg = config_dir
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()));
    let mut catalog = flown6_catalog::Catalog {
        root: PathBuf::new(),
        descriptions: Vec::new(),
        skipped: Vec::new(),
    };
    let dirs = flown6_catalog::importers::dirs(cfg.as_deref());
    let r = flown6_catalog::importers::add(&mut catalog, &dirs);
    let folders: Vec<serde_json::Value> = candidates(cfg.as_deref())
        .iter()
        .map(|d| serde_json::json!({ "path": d, "exists": d.is_dir() }))
        .collect();
    if json {
        return out::json(
            "importers",
            &serde_json::json!({
                "folders": folders,
                "loaded": r.added.iter().map(|(id, f)| serde_json::json!({ "id": id, "file": f })).collect::<Vec<_>>(),
                "errors": r.errors.iter().map(|(f, e)| serde_json::json!({ "file": f, "error": e })).collect::<Vec<_>>(),
                "duplicates": r.duplicates.iter().map(|(id, f)| serde_json::json!({ "id": id, "file": f })).collect::<Vec<_>>(),
            }),
        );
    }
    println!("Importer folders (every *.yaml in them is loaded for each run):");
    for d in candidates(cfg.as_deref()) {
        println!(
            "  {} {}",
            d.display(),
            if d.is_dir() { "" } else { "(does not exist)" }
        );
    }
    if r.added.is_empty() && r.errors.is_empty() {
        println!("No importers found.");
    }
    for (id, f) in &r.added {
        println!("  loaded  {id}  ({})", f.display());
    }
    for (f, e) in &r.errors {
        println!("  ERROR   {}: {e}", f.display());
    }
    for (id, f) in &r.duplicates {
        println!("  skipped {} (id {id} already loaded)", f.display());
    }
    Ok(())
}

fn test(importer: &Path, data: &Path, n: usize, json: bool) -> CliResult {
    let dir = importer
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let loaded = flown6_catalog::importers::load_file(importer, dir).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!(
            "{}: {}",
            importer.display(),
            flown6_catalog::importers::describe(&e)
        ))
    })?;
    // A single file is tested in its folder, but only it is matched.
    let (folder, only) = if data.is_file() {
        let name = data
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        (
            data.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_path_buf(),
            Some(name),
        )
    } else {
        (data.to_path_buf(), None)
    };
    let mut loaded = loaded;
    if let Some(name) = &only {
        // Same rows as with the importer's glob, restricted to this file: the glob is
        // checked separately below so that a mismatch is reported, not hidden.
        let matches = flown6_catalog::glob::Glob::new(&loaded.desc.source.path_glob)
            .map(|g| g.matches(name))
            .unwrap_or(false);
        if !matches && !json {
            println!(
                "Note: path_glob `{}` does not match `{name}`; tested anyway. In a run this file \
                 would not be read.",
                loaded.desc.source.path_glob
            );
        }
        loaded.desc.source.path_glob = glob_literal(name);
    }
    let tmp = tempfile::tempdir().map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!(e))
    })?;
    let out_case = tmp.path().join("test.case");
    let (report, artifacts) = flown6_engine::validate::run_single(&loaded, dir, &folder, &out_case)
        .map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!(e))
        })?;
    let res = report.results.first();
    let files: Vec<_> = res.map(|r| r.files.iter().collect()).unwrap_or_default();
    if json {
        return out::json(
            "importer_test",
            &serde_json::json!({
                "id": loaded.desc.id,
                "files": files.iter().map(|f| serde_json::json!({
                    "path": f.path, "rows": f.rows, "errors": f.errors,
                    "error": f.error, "samples": f.error_samples,
                })).collect::<Vec<_>>(),
                "rows": artifacts.iter().take(n).map(|a| serde_json::json!({
                    "file": a.source_path, "at": a.source_ref, "data": a.data, "error": a.error,
                })).collect::<Vec<_>>(),
                "total": artifacts.len(),
            }),
        );
    }
    println!("Importer {}", loaded.desc.id);
    if files.is_empty() {
        println!(
            "No file matched path_glob `{}` in {}.",
            loaded.desc.source.path_glob,
            folder.display()
        );
    }
    for f in &files {
        println!(
            "  {}: {} row(s), {} conversion error(s){}",
            f.path,
            f.rows,
            f.errors,
            f.error
                .as_ref()
                .map(|e| format!(", FILE ERROR: {e}"))
                .unwrap_or_default()
        );
        for s in &f.error_samples {
            println!("    e.g. {s}");
        }
    }
    for a in artifacts.iter().take(n) {
        let fields: Vec<String> = a
            .data
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| match v {
                serde_json::Value::String(s) => format!("{k}={s}"),
                other => format!("{k}={other}"),
            })
            .collect();
        println!("  [{}] {}", a.source_ref, fields.join(" | "));
        if let Some(e) = &a.error {
            println!("      error: {e}");
        }
    }
    if artifacts.len() > n {
        println!("  … {} more", artifacts.len() - n);
    }
    Ok(())
}

/// A glob that matches exactly this file name (glob characters escaped as classes).
fn glob_literal(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '*' | '?' | '[' | ']' | '{' | '}' => format!("[{c}]"),
            c => c.to_string(),
        })
        .collect()
}
