//! `flowN6 sample --image <path> --file <path> [-n 5] [--redact]`: sample rows; the agent tool
//! always calls this with `--redact`.

use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Image (directory, archive, disk image, …); only read.
    #[arg(long)]
    pub image: PathBuf,
    /// Path in the image.
    #[arg(long)]
    pub file: String,
    /// Rows per table (max. 50).
    #[arg(short = 'n', default_value_t = 5)]
    pub n: usize,
    /// Replace contents with the redactor (numbers as a value range, blobs as length + 8 bytes hex).
    #[arg(long)]
    pub redact: bool,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let mut image = super::open_image(&a.image)?;
    // Encoded test files (ADR 0055) are only decoded in the fixture folders of a catalog.
    if flown6_catalog::fixture::in_catalog_fixtures(&a.image) {
        image = flown6_engine::fixture_image::with_decoded(image).map_err(input)?;
    }
    let rep = flown6_engine::sample::sample_file(image.as_ref(), &a.file, a.n, a.redact)
        .map_err(input)?;
    if json {
        return out::json("sample", &rep);
    }
    println!(
        "{} [{}]{}",
        rep.path,
        rep.ty,
        if rep.redacted {
            " – redacted"
        } else {
            " – UNREDACTED"
        }
    );
    for t in &rep.tables {
        println!(
            "Table {} ({} rows): {}",
            t.name,
            t.row_count,
            t.columns.join(" | ")
        );
        for r in &t.rows {
            let cells: Vec<String> = r.iter().map(|v| v.to_string()).collect();
            println!("  {}", cells.join(" | "));
        }
        if let Some(rg) = &t.ranges {
            for (c, s) in &rg.0 {
                println!(
                    "  Range {c}: min {} max {} example {}",
                    s.min, s.max, s.example
                );
            }
        }
        if let Some(e) = &t.error {
            println!("  Table damaged: {e}");
        }
    }
    if let Some(t) = &rep.tree {
        println!("{}", serde_json::to_string_pretty(t).unwrap_or_default());
    }
    for e in rep.entries.iter().flatten() {
        match e {
            serde_json::Value::String(s) => println!("  {s}"),
            other => println!("  {other}"),
        }
    }
    if let Some(forms) = &rep.forms {
        println!("Most common row shapes:");
        for (c, f) in forms {
            println!("  {c:>6}  {f}");
        }
    }
    Ok(())
}
