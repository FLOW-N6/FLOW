//! `flowN6 audit verify --case <case>`: checks the seals of the case's activity log (ADR 0090 §3,
//! ADR 0091 phase 6). Read-only: checking never seals or changes anything.

use crate::out::{self, CliResult, input, validation};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Sub,
}

#[derive(clap::Subcommand)]
pub enum Sub {
    /// Recompute every seal of the activity log from the first entry on; exit 2 if an entry or a
    /// seal was changed.
    Verify {
        /// Case file (`case.db`) or case folder.
        #[arg(long)]
        case: PathBuf,
    },
    /// Check the seal of an acquisition report (`<image>.acquire.json`) and of its error log;
    /// exit 2 if the report or the error log was changed after the acquisition.
    Acquisition {
        /// The report, `<image>.acquire.json`.
        #[arg(long)]
        report: PathBuf,
    },
    /// Check the audit log of this node in network mode (sign-ins, opened cases): every line
    /// against the one before, also across rotated files; exit 2 if a line was changed.
    Node,
    /// Record who opened which record, conversation or media file (default), or stop doing so
    /// for this case; the switch itself is an entry of the activity log.
    Viewing {
        /// Case file (`case.db`) or case folder.
        #[arg(long)]
        case: PathBuf,
        /// Stop recording viewing for this case.
        #[arg(long, conflicts_with = "on")]
        off: bool,
        /// Record viewing again.
        #[arg(long)]
        on: bool,
        /// Name recorded as the author of the switch.
        #[arg(long)]
        author: Option<String>,
    },
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.command {
        Sub::Verify { case } => verify(&case, json),
        Sub::Node => node(json),
        Sub::Acquisition { report } => acquisition(&report, json),
        Sub::Viewing {
            case,
            off,
            on,
            author,
        } => viewing(&case, off, on, author, json),
    }
}

fn sidecar(case: &Path) -> Result<PathBuf, out::CliError> {
    if flown6_case::fall::is_fall(case) {
        let f = flown6_case::fall::Fall::open(case).map_err(input)?;
        return Ok(f.notes_path());
    }
    Ok(flown6_case::store::default_notes(case))
}

fn verify(case: &Path, json: bool) -> CliResult {
    let path = sidecar(case)?;
    if !path.is_file() {
        return Err(input(anyhow::anyhow!(
            "{} has no activity log ({} is missing)",
            case.display(),
            path.display()
        )));
    }
    let conn = rusqlite::Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(input)?;
    let has_seals: bool = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE name = 'activity_seal'")
        .and_then(|mut s| s.exists([]))
        .map_err(input)?;
    if !has_seals {
        return Err(input(anyhow::anyhow!(
            "The activity log of {} has no seals yet; open the case once with this version of FLOW",
            case.display()
        )));
    }
    let check = flown6_case::activity::verify_activity(&conn).map_err(input)?;
    if json {
        out::json("audit_verify", &check)?;
    } else if check.ok {
        println!(
            "Activity log intact: {} seals up to entry {}{}",
            check.seals,
            check.sealed_upto,
            if check.unsealed > 0 {
                format!(", {} newer entries not sealed yet", check.unsealed)
            } else {
                String::new()
            }
        );
        if let Some(h) = &check.last_hash {
            println!("Last seal: {h}");
        }
    }
    if !check.ok {
        return Err(validation(anyhow::anyhow!(
            "The activity log of {} was changed: seal {} does not match its entries",
            case.display(),
            check.first_bad_seal.unwrap_or_default()
        )));
    }
    Ok(())
}

fn viewing(case: &Path, off: bool, on: bool, author: Option<String>, json: bool) -> CliResult {
    let path = sidecar(case)?;
    let n = flown6_case::notes::Notes::open_unbound(&path).map_err(input)?;
    const KEY: &str = "audit.viewing";
    if off || on {
        let author = author
            .or_else(|| std::env::var("USERNAME").ok())
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| "unknown".into());
        n.set_setting(KEY, if off { "off" } else { "on" })
            .map_err(input)?;
        n.log(
            &author,
            if off {
                "audit.viewing_off"
            } else {
                "audit.viewing_on"
            },
            None,
            None,
        )
        .map_err(input)?;
    }
    let recording = n.setting(KEY).map_err(input)?.as_deref() != Some("off");
    if json {
        out::json(
            "audit_viewing",
            &serde_json::json!({ "recording": recording }),
        )?;
    } else {
        println!(
            "Viewing is {} for {}",
            if recording {
                "recorded"
            } else {
                "not recorded"
            },
            case.display()
        );
    }
    Ok(())
}

fn node(json: bool) -> CliResult {
    use flown6_view::net::browser::{AUDIT_FILE, verify_audit_file};
    let dir = flown6_log::dirs::config_dir()
        .ok_or_else(|| input(anyhow::anyhow!("No configuration folder")))?
        .join("net");
    // Oldest rotated file first, the current one last: the chain runs through all of them.
    let mut files: Vec<PathBuf> = (1..=9)
        .rev()
        .map(|i| dir.join(format!("{AUDIT_FILE}.{i}")))
        .filter(|p| p.is_file())
        .collect();
    let current = dir.join(AUDIT_FILE);
    if current.is_file() {
        files.push(current);
    }
    if files.is_empty() {
        return Err(input(anyhow::anyhow!(
            "This machine has no node audit log ({} is missing)",
            dir.join(AUDIT_FILE).display()
        )));
    }
    let mut prev = String::new();
    let mut lines = 0usize;
    for f in &files {
        let text = std::fs::read_to_string(f).map_err(input)?;
        // A rotated file older than the kept ones starts the chain somewhere: take its first
        // line's `prev` as the start.
        if f == &files[0]
            && let Some(first) = text.lines().find(|l| !l.trim().is_empty())
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(first)
        {
            prev = v["prev"].as_str().unwrap_or_default().to_string();
        }
        match verify_audit_file(&text, prev.clone()) {
            Ok(n) => lines += n,
            Err(line) => {
                return Err(validation(anyhow::anyhow!(
                    "The node audit log was changed: {} line {line}",
                    f.display()
                )));
            }
        }
        if let Some(h) = text
            .lines()
            .rev()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find_map(|v| v["hash"].as_str().map(str::to_string))
        {
            prev = h;
        }
    }
    if json {
        out::json(
            "audit_node",
            &serde_json::json!({ "ok": true, "lines": lines, "last_hash": prev }),
        )?;
    } else {
        println!(
            "Node audit log intact: {lines} lines in {} files",
            files.len()
        );
        if !prev.is_empty() {
            println!("Last hash: {prev}");
        }
    }
    Ok(())
}

fn acquisition(report: &Path, json: bool) -> CliResult {
    let c = flown6_acquire::report::check_seal(report).map_err(input)?;
    if json {
        out::json("audit_acquisition", &c)?;
    }
    if !c.sealed {
        return Err(input(anyhow::anyhow!(
            "{} has no seal (written before FLOW sealed its reports)",
            report.display()
        )));
    }
    if !c.report_ok {
        return Err(validation(anyhow::anyhow!(
            "The acquisition report {} was changed after the acquisition",
            report.display()
        )));
    }
    if !c.files_changed.is_empty() {
        return Err(validation(anyhow::anyhow!(
            "Files of the acquisition {} were changed or are missing: {}",
            report.display(),
            c.files_changed.join(", ")
        )));
    }
    if c.errors_ok == Some(false) {
        return Err(validation(anyhow::anyhow!(
            "The error log of {} was changed after the acquisition",
            report.display()
        )));
    }
    if !json {
        println!(
            "Acquisition report intact ({}){}",
            c.state.as_deref().unwrap_or("?"),
            match c.errors_ok {
                Some(true) => ", error log intact",
                None => ", no error log to check",
                Some(false) => "",
            }
        );
        if let Some(s) = &c.seal {
            println!("Seal: {s}");
        }
    }
    Ok(())
}
