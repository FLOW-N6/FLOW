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
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.command {
        Sub::Verify { case } => verify(&case, json),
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
