//! `flown6-hub` – central DB of the verification on the device (ADR 0024).
//!
//! A program of its own, not part of the case programs: it may bind to a public address and is
//! meant to run behind a TLS reverse proxy. Exit codes: 0 success, 1 input, 4 internal error.

use anyhow::Context;
use clap::{Parser, Subcommand};
use flown6_hub::Status;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "flown6-hub",
    version,
    about = "Central DB of the verification on the device (FLOW)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the server (website and API).
    Serve {
        #[arg(long)]
        db: PathBuf,
        /// Address, e.g. 127.0.0.1:8080 behind a reverse proxy.
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
        /// Client address for the rate limits from the last `X-Forwarded-For` entry. Only behind
        /// a reverse proxy that sets this header.
        #[arg(long)]
        trust_proxy: bool,
        /// Requests per client address and minute.
        #[arg(long, default_value_t = flown6_hub::web::Config::default().requests_per_minute)]
        requests_per_minute: u32,
        /// Submissions per client address and minute.
        #[arg(long, default_value_t = flown6_hub::web::Config::default().submissions_per_minute)]
        submissions_per_minute: u32,
        /// New submissions of unconfirmed reviewers per client address and day.
        #[arg(long, default_value_t = flown6_hub::web::Config::default().pending_per_day)]
        pending_per_day: u32,
        /// Stored submissions of unconfirmed reviewers in total.
        #[arg(long, default_value_t = flown6_hub::web::Config::default().max_pending_total)]
        max_pending_total: u64,
    },
    /// Manage reviewers (only the operator sees identities).
    Reviewers {
        #[command(subcommand)]
        command: ReviewersCmd,
    },
    /// Print the coverage snapshot `flown6-coverage/1`.
    Coverage {
        #[arg(long)]
        db: PathBuf,
    },
}

#[derive(Subcommand)]
enum ReviewersCmd {
    /// All reviewers with status, identity and key.
    List {
        #[arg(long)]
        db: PathBuf,
        /// As JSON (one line per reviewer).
        #[arg(long)]
        json: bool,
    },
    /// Confirm a reviewer (alias or public key).
    Confirm {
        #[arg(long)]
        db: PathBuf,
        who: String,
    },
    /// Revoke a reviewer; their results no longer count, new submissions are rejected.
    Revoke {
        #[arg(long)]
        db: PathBuf,
        who: String,
    },
}

/// Input error (exit 1).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct InputError(String);

/// Output for the operator at the terminal (results of commands). Diagnostics are events
/// (`flown6_log`, ADR 0090).
macro_rules! say {
    ($($a:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($a)*);
    }};
}

/// Like [`say!`] on stderr (status lines, errors for the operator).
macro_rules! say_err {
    ($($a:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($a)*);
    }};
}

mod codes {
    flown6_log::codes! {
        /// The hub serves; fields: none (the address is configuration of the operator).
        SERVE = "hub.serve", "hub server started";
        /// A command of the hub failed; fields: exit code.
        COMMAND_FAILED = "hub.command_failed", "hub command failed";
    }
}

fn main() {
    // Diagnostic log (ADR 0090): `<config>/logs/flown6-hub.jsonl`, technical class at most.
    flown6_log::init(flown6_log::Options {
        program: "flown6-hub",
        version: env!("CARGO_PKG_VERSION"),
        config_dir: flown6_log::dirs::config_dir(),
        panic_hook: true,
    });
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            std::process::exit(if e.use_stderr() { 1 } else { 0 });
        }
    };
    if let Err(e) = run(cli) {
        let code = if e.is::<InputError>() { 1 } else { 4 };
        for cause in e.chain() {
            if let Some(d) = cause.downcast_ref::<flown6_hub::SubmitError>() {
                flown6_log::report(flown6_log::Level::Warn, d);
            } else if let Some(d) = cause.downcast_ref::<rusqlite::Error>() {
                flown6_log::report(flown6_log::Level::Warn, d);
            } else if let Some(d) = cause.downcast_ref::<std::io::Error>() {
                flown6_log::report(flown6_log::Level::Warn, d);
            }
        }
        flown6_log::error!(codes::COMMAND_FAILED, exit = flown6_log::tech(code));
        say_err!("flown6-hub: {e:#}");
        std::process::exit(code);
    }
}

fn open(db: &std::path::Path) -> anyhow::Result<rusqlite::Connection> {
    flown6_hub::open(db).with_context(|| format!("Database {}", db.display()))
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Serve {
            db,
            bind,
            trust_proxy,
            requests_per_minute,
            submissions_per_minute,
            pending_per_day,
            max_pending_total,
        } => serve(
            open(&db)?,
            &bind,
            flown6_hub::web::Config {
                requests_per_minute,
                submissions_per_minute,
                pending_per_day,
                max_pending_total,
                trust_proxy,
            },
        ),
        Command::Coverage { db } => {
            let c = flown6_hub::coverage(&open(&db)?)?;
            say!("{}", serde_json::to_string_pretty(&c)?);
            Ok(())
        }
        Command::Reviewers { command } => match command {
            ReviewersCmd::List { db, json } => {
                let rows = flown6_hub::reviewers(&open(&db)?)?;
                if json {
                    for r in &rows {
                        say!("{}", serde_json::to_string(r)?);
                    }
                } else if rows.is_empty() {
                    say!("No reviewers.");
                } else {
                    for r in &rows {
                        say!(
                            "{:<24} {:<10} {} | {} | {}\n  key {}  submissions {}  first {}  last {}",
                            r.alias,
                            r.status.as_str(),
                            r.name,
                            r.organisation,
                            r.contact,
                            r.public_key,
                            r.submissions,
                            r.first_seen,
                            r.last_seen
                        );
                    }
                }
                Ok(())
            }
            ReviewersCmd::Confirm { db, who } => set(&db, &who, Status::Confirmed),
            ReviewersCmd::Revoke { db, who } => set(&db, &who, Status::Revoked),
        },
    }
}

fn set(db: &std::path::Path, who: &str, status: Status) -> anyhow::Result<()> {
    match flown6_hub::set_status(&open(db)?, who, status)? {
        Some(alias) => {
            say!("{alias}: {}", status.as_str());
            Ok(())
        }
        None => Err(InputError(format!("No reviewer with alias or key `{who}`")).into()),
    }
}

fn serve(
    conn: rusqlite::Connection,
    bind: &str,
    config: flown6_hub::web::Config,
) -> anyhow::Result<()> {
    let rt = tokio::runtime::Runtime::new().context("runtime")?;
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(bind)
            .await
            .map_err(|e| InputError(format!("--bind {bind}: {e}")))?;
        flown6_log::info!(codes::SERVE);
        say_err!(
            "flown6-hub: listening on http://{}",
            listener.local_addr().context("address")?
        );
        flown6_hub::web::serve(listener, conn, config, async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("Server")
    })
}
