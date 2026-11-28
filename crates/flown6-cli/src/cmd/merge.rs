//! `flowN6 merge`: merge several case files (one image each) into a new case. The
//! sources stay unchanged; tags, comments and bookmarks of their sidecars are carried over.

use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// New case file.
    #[arg(long)]
    pub out: PathBuf,
    /// Sources as `Name=path/to/case.db` (at least two); the name becomes the path prefix.
    #[arg(required = true, num_args = 2..)]
    pub sources: Vec<String>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let mut sources = vec![];
    for s in &a.sources {
        let (name, path) = s.split_once('=').ok_or_else(|| {
            input(anyhow::anyhow!(
                "source “{s}”: expected Name=path/to/case.db"
            ))
        })?;
        let case = PathBuf::from(path);
        flown6_case::check_case(&case).map_err(input)?;
        sources.push(flown6_case::merge::Source {
            name: name.to_string(),
            case,
        });
    }
    if a.out.exists() {
        return Err(input(anyhow::anyhow!("{} already exists", a.out.display())));
    }
    let _cleanup =
        crate::cancel::cleanup_on_cancel(vec![crate::cancel::Target::Path(a.out.clone())]);
    let report =
        flown6_case::merge::merge(&sources, &a.out, &mut |m| out::progress(m)).map_err(input)?;
    for w in &report.warnings {
        out::progress(&format!("Note: {w}"));
    }
    if json {
        return out::json("merge", &report);
    }
    println!(
        "{} sources → {}: {} records, {} files, {} media, {} annotations carried over",
        report.sources.len(),
        a.out.display(),
        report.artifacts,
        report.source_files,
        report.media,
        report.annotations
    );
    Ok(())
}
