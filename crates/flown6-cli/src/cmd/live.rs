//! `flowN6 live`: acquire volatile data and RAM of the running system (ADR 0063),
//! before a disk acquisition. Thin layer over `flown6_acquire::volatile`.

use crate::out::{self, CliResult, abort, human, input};
use flown6_acquire::Event;
use flown6_acquire::volatile::{MemFormat, acquire_memory, collect_volatile};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Sub,
}

#[derive(clap::Subcommand)]
pub enum Sub {
    /// Collect volatile data (system time, connections, ARP, routes, processes, open ports,
    /// sessions, interfaces) into a new folder, with hash list and report.
    Volatile(VolatileArgs),
    /// Acquire RAM: Linux via /proc/kcore (root), Windows with WinPmem next to FLOW
    /// (administrator); not possible on macOS.
    Memory(MemoryArgs),
}

#[derive(clap::Args)]
pub struct VolatileArgs {
    /// New folder for the results (must not exist).
    #[arg(short, long)]
    pub out: PathBuf,
}

#[derive(clap::Args)]
pub struct MemoryArgs {
    /// Target file (without extension: `.lime` or `.raw`); never overwritten.
    #[arg(short, long)]
    pub out: PathBuf,
    /// `lime` (default on Linux) or `raw` (gaps filled with zeros; default on Windows).
    #[arg(long, value_parser = parse_format)]
    pub format: Option<MemFormat>,
}

fn parse_format(s: &str) -> Result<MemFormat, String> {
    MemFormat::parse(s).ok_or_else(|| format!("unknown format `{s}` (lime or raw)"))
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.command {
        Sub::Volatile(v) => volatile(v, json),
        Sub::Memory(m) => memory(m, json),
    }
}

fn tracker(kind: &str, out: &std::path::Path) -> flown6_view::runs::Tracker {
    // Status file for FLOW (ADR 0014); the source is the running system.
    flown6_view::runs::Tracker::start(
        flown6_view::launcher::config_dir(&Default::default()).as_deref(),
        kind,
        "Running system",
        Some(&out.display().to_string()),
    )
}

fn on_event<'a>(
    p: &'a mut out::Progress,
    tracker: &'a flown6_view::runs::Tracker,
) -> impl FnMut(Event) + 'a {
    move |e: Event| {
        if let Event::Progress {
            phase, done, total, ..
        } = &e
        {
            let pct = (*total > 0).then(|| *done as f64 * 100.0 / *total as f64);
            tracker.progress(phase, pct, None);
        }
        p.event(&e);
    }
}

fn volatile(a: VolatileArgs, json: bool) -> CliResult {
    let tracker = tracker("live-volatile", &a.out);
    let cancel = crate::cancel::begin();
    let mut p = out::Progress::new(json);
    let result = collect_volatile(&a.out, &mut on_event(&mut p, &tracker), &cancel);
    p.finish();
    let report = match result {
        Ok(r) => r,
        Err(flown6_acquire::AcquireError::Cancelled) => {
            tracker.finish("cancelled", None, Some(out::EXIT_ABORT), None);
            return Err(abort(anyhow::anyhow!("cancelled")));
        }
        Err(e) => {
            tracker.finish("failed", None, Some(out::EXIT_INPUT), Some(e.to_string()));
            return Err(input(e));
        }
    };
    match report.state.as_str() {
        "done" => tracker.finish("done", None, Some(0), None),
        "cancelled" => tracker.finish(
            "cancelled",
            None,
            Some(out::EXIT_ABORT),
            report.error.clone(),
        ),
        _ => tracker.finish("failed", None, Some(out::EXIT_INPUT), report.error.clone()),
    }
    if json {
        out::json("live-volatile", &report)?;
    } else {
        for s in &report.sections {
            println!(
                "{:<32} {:>6}  {}{}",
                s.label,
                s.records,
                s.file.as_deref().unwrap_or("-"),
                s.error
                    .as_deref()
                    .map(|e| format!("  ERROR: {e}"))
                    .unwrap_or_default()
            );
        }
        println!(
            "Files: {} (hash list {})",
            report.files.len(),
            report.files_list
        );
        println!("SHA-256 hash list: {}", report.files_list_sha256);
        if let Some(r) = &report.report_file {
            println!("Report: {r}");
        }
        for w in &report.warnings {
            eprintln!("Note: {w}");
        }
    }
    match report.state.as_str() {
        "done" => Ok(()),
        "cancelled" => Err(abort(anyhow::anyhow!("cancelled"))),
        _ => Err(input(anyhow::anyhow!(
            "{}",
            report.error.unwrap_or_else(|| "failed".into())
        ))),
    }
}

fn memory(a: MemoryArgs, json: bool) -> CliResult {
    let format = a.format.unwrap_or_else(MemFormat::platform_default);
    let tracker = tracker("live-memory", &a.out);
    let cancel = crate::cancel::begin();
    let mut p = out::Progress::new(json);
    let result = acquire_memory(&a.out, format, &mut on_event(&mut p, &tracker), &cancel);
    p.finish();
    let report = match result {
        Ok(r) => r,
        Err(flown6_acquire::AcquireError::Cancelled) => {
            tracker.finish("cancelled", None, Some(out::EXIT_ABORT), None);
            return Err(abort(anyhow::anyhow!("cancelled")));
        }
        Err(e) => {
            tracker.finish("failed", None, Some(out::EXIT_INPUT), Some(e.to_string()));
            return Err(input(e));
        }
    };
    tracker.finish("done", None, Some(0), None);
    if json {
        return out::json("live-memory", &report);
    }
    println!("Source:  {}", report.method);
    println!("Image:   {} ({})", report.target, report.format);
    println!("Size:    {}", human(report.image_bytes));
    if let Some(m) = &report.hashes.md5 {
        println!("MD5:     {m}");
    }
    if let Some(s) = &report.hashes.sha1 {
        println!("SHA-1:   {s}");
    }
    println!("SHA-256: {}", report.hashes.sha256);
    if let Some(r) = &report.report_file {
        println!("Report: {r}");
    }
    for w in &report.warnings {
        eprintln!("Note: {w}");
    }
    Ok(())
}
