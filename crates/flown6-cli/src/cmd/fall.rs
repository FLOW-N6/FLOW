//! `flowN6 fall`: case with several exhibits (ADR 0033). A case is a folder with
//! `fall.json`; every exhibit keeps its case file, the viewer reads the case index.

use crate::out::{self, CliResult, input};
use flown6_case::fall::{BuildOptions, Fall, IndexPlan};
use serde_json::json;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub cmd: Sub,
}

#[derive(clap::Subcommand)]
pub enum Sub {
    /// Create a new case (folder with `fall.json`).
    New {
        /// Case folder (is created).
        dir: PathBuf,
        /// Name of the case.
        #[arg(long)]
        name: String,
        /// Case reference number.
        #[arg(long)]
        reference: Option<String>,
    },
    /// Add a finished case file as an exhibit and update the case index.
    Add {
        /// Case folder.
        dir: PathBuf,
        /// Case file of the exhibit.
        #[arg(long)]
        case: PathBuf,
        /// Identifier (path prefix, immutable); default: next free `A1`, `A2`, …
        #[arg(long)]
        id: Option<String>,
        /// Label, e.g. "iPhone suspect".
        #[arg(long)]
        name: Option<String>,
        /// Image the case file was created from (raw data in the viewer).
        #[arg(long)]
        image: Option<PathBuf>,
        /// Do not update the case index (e.g. when adding several exhibits one after another).
        #[arg(long)]
        no_index: bool,
    },
    /// Remove an exhibit from the case (the case file stays in place).
    Remove {
        /// Case folder.
        dir: PathBuf,
        /// Identifier of the exhibit.
        id: String,
        /// Do not rebuild the case index now (it is rebuilt on the next `flowN6 fall index` or
        /// when the case is opened with confirmation).
        #[arg(long)]
        no_index: bool,
    },
    /// Bring the case index up to date with the exhibits (append or rebuild).
    Index {
        /// Case folder.
        dir: PathBuf,
        /// Rebuild, even if it is up to date. The new index is built beside the previous one,
        /// which stays usable until the new one replaces it.
        #[arg(long)]
        rebuild: bool,
        /// Content index for the content filter (ADR 0067): `on` builds it (about as large as the
        /// record data again), `off` removes it, `auto` (the default) builds it from 1,000,000
        /// records on. Stays set for later index updates.
        #[arg(long, value_parser = ["on", "off", "auto"])]
        content_index: Option<String>,
        /// Full-text search finds German spelling variants of each other (Grüße, Grüsse,
        /// Gruesse): `on` or `off`. Stays set for later index updates; a change rebuilds the case
        /// index.
        #[arg(long, value_parser = ["on", "off"])]
        fts_fold: Option<String>,
        /// Afterwards give the free space inside the index back to the drive (e.g. after
        /// `--content-index off`; otherwise later updates reuse it). Needs about the size of the
        /// index as temporary space; the case cannot be opened meanwhile.
        #[arg(long)]
        compact: bool,
    },
    /// Show case, exhibits and state of the index.
    Show {
        /// Case folder.
        dir: PathBuf,
    },
}

fn author() -> String {
    super::author_or(None, "flowN6")
}

/// Ctrl+C while the case index is built: remove the half-written next state (exit 3). An index
/// appended in place keeps its marker and is rebuilt on the next update.
fn cleanup_index(f: &Fall) -> crate::cancel::CleanupGuard {
    let name = f
        .index_path()
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    crate::cancel::cleanup_on_cancel(vec![crate::cancel::Target::Prefix(
        f.dir.clone(),
        format!("{name}.partial"),
    )])
}

/// Brings the index up to date; `force`: rebuild even if it is up to date.
fn index(f: &Fall, json: bool, force: bool) -> CliResult {
    let _cleanup = cleanup_index(f);
    let opts = BuildOptions {
        force,
        ..Default::default()
    };
    let r = f
        .build_index_opts(&mut |m| out::progress(m), &opts)
        .map_err(input)?;
    // Up to date, but from an older version: add what is missing (path order).
    if r.mode == "fresh" {
        f.complete_index(&mut |m| out::progress(m)).map_err(input)?;
    }
    for w in &r.warnings {
        out::progress(&format!("Note: {w}"));
    }
    if json {
        return out::json("fall-index", &r);
    }
    match r.mode.as_str() {
        "fresh" => println!("Case index up to date ({})", f.index_path().display()),
        "empty" => println!("Case without exhibits, no index"),
        m => println!(
            "Case index {}: {} records, {} of them new ({}), {:.1} s",
            if m == "append" { "appended" } else { "rebuilt" },
            r.artifacts,
            r.added_artifacts,
            r.added.join(", "),
            r.seconds
        ),
    }
    Ok(())
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.cmd {
        Sub::New {
            dir,
            name,
            reference,
        } => {
            flown6_case::fall::check_new_case_dir(&dir).map_err(input)?;
            let f = Fall::create(&dir, &name, reference.as_deref()).map_err(input)?;
            if json {
                return out::json("fall", &f.manifest);
            }
            println!("Case “{}” created: {}", f.manifest.name, dir.display());
            Ok(())
        }
        Sub::Add {
            dir,
            case,
            id,
            name,
            image,
            no_index,
        } => {
            let mut f = Fall::open(&dir).map_err(input)?;
            if let Some(i) = image.as_deref().filter(|i| !i.exists()) {
                out::progress(&format!(
                    "Note: the image {} does not exist; raw data of this exhibit is not available until it is found there.",
                    i.display()
                ));
            }
            // Without `--id` the next free identifier is chosen under the lock of `fall.json`:
            // several runs adding at the same time each get their own.
            let e = f
                .add_exhibit_as(
                    id.as_deref(),
                    name.as_deref().unwrap_or(""),
                    &case,
                    image.as_deref(),
                    &author(),
                )
                .map_err(input)?;
            out::progress(&format!("Exhibit {} ({}) added", e.id, e.name));
            if no_index {
                return if json {
                    out::json("fall-exhibit", &e)
                } else {
                    Ok(())
                };
            }
            index(&f, json, false)
        }
        Sub::Remove { dir, id, no_index } => {
            let mut f = Fall::open(&dir).map_err(input)?;
            let e = f.remove_exhibit(&id, &author()).map_err(input)?;
            out::progress(&format!("Exhibit {} ({}) removed", e.id, e.name));
            if no_index {
                return if json {
                    out::json("fall-exhibit", &e)
                } else {
                    Ok(())
                };
            }
            index(&f, json, false)
        }
        Sub::Index {
            dir,
            rebuild,
            content_index,
            fts_fold,
            compact,
        } => {
            let mut f = Fall::open(&dir).map_err(input)?;
            if let Some(v) = fts_fold {
                f.set_fts_fold(v == "on").map_err(input)?;
            }
            if let Some(v) = content_index {
                let on = match v.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                };
                f.set_content_index(on).map_err(input)?;
            }
            // A forced rebuild deletes nothing first: it is written beside the index and replaces
            // it only when complete (an interruption leaves the previous index usable).
            if !compact {
                return index(&f, json, rebuild);
            }
            // Compacting prints nothing on stdout: with `--json` the index report stays the
            // only document there.
            index(&f, json, rebuild)?;
            let before = std::fs::metadata(f.current_index()).map_or(0, |m| m.len());
            if f.compact_index(&mut |m| out::progress(m)).map_err(input)? {
                let after = std::fs::metadata(f.current_index()).map_or(0, |m| m.len());
                out::progress(&format!(
                    "Case index compacted: {} MB → {} MB",
                    before >> 20,
                    after >> 20
                ));
            }
            Ok(())
        }
        Sub::Show { dir } => {
            let f = Fall::open(&dir).map_err(input)?;
            let plan = match f.index_plan() {
                IndexPlan::Fresh => "up to date".to_string(),
                IndexPlan::Append(n) => {
                    format!(
                        "{} exhibit(s) to append",
                        f.manifest.exhibits.len().saturating_sub(n)
                    )
                }
                IndexPlan::Rebuild(why) => format!("to be rebuilt: {why}"),
            };
            if json {
                return out::json("fall", &json!({ "fall": f.manifest, "index": plan }));
            }
            let m = &f.manifest;
            println!(
                "Case “{}”{}",
                m.name,
                m.reference
                    .as_ref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default()
            );
            for e in &m.exhibits {
                println!(
                    "  {}  {}  {}{}",
                    e.id,
                    e.name,
                    e.case,
                    e.image
                        .as_ref()
                        .map(|i| format!("  [Image {i}]"))
                        .unwrap_or_default()
                );
            }
            println!("Case index: {plan}");
            if f.fts_fold_wanted() {
                println!(
                    "Full-text search: German spelling variants folded (ß/ss, ä/ae, ö/oe, ü/ue)"
                );
            }
            Ok(())
        }
    }
}
