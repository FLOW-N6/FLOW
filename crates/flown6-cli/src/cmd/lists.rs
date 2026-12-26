//! `flowN6 lists`: list matching (ADR 0019) without the viewer – create, match,
//! show and remove lists in the sidecar. The case file is only read.

use crate::out::{self, CliResult, input, internal};
use flown6_case::lists::{self, Format, Kind, Policy};
use flown6_case::notes::Notes;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(clap::Subcommand)]
pub enum Action {
    /// Create a list from a file and match it.
    Add {
        /// Case file, or case folder with exhibits (its case index and `fall.notes.db`).
        case: PathBuf,
        /// Name of the list.
        #[arg(long)]
        name: String,
        /// File of the list (text, CSV, NSRL RDS, VICS JSON or terms).
        #[arg(long)]
        file: PathBuf,
        /// Kind: hash, keyword or pdq.
        #[arg(long, default_value = "hash")]
        kind: String,
        /// Effect: alert (highlight), known (known, can be hidden), block (blocked).
        #[arg(long, default_value = "alert")]
        policy: String,
        /// Format: auto, lines, csv, nsrl, vics.
        #[arg(long, default_value = "auto")]
        format: String,
        /// Only create, do not match.
        #[arg(long)]
        no_match: bool,
    },
    /// Re-match lists (all or one).
    Match {
        /// Case file (case.db) or case folder with exhibits.
        case: PathBuf,
        /// Only this list (id from `lists show`); default: all lists.
        #[arg(long)]
        id: Option<i64>,
    },
    /// Show lists; with `--id` the values with hits.
    Show {
        /// Case file (case.db) or case folder with exhibits.
        case: PathBuf,
        /// Show this list (id) with the values that have hits.
        #[arg(long)]
        id: Option<i64>,
        /// At most this many values with `--id`.
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Remove a list with its hits.
    Remove {
        /// Case file (case.db) or case folder with exhibits.
        case: PathBuf,
        /// The list to remove (id from `lists show`).
        #[arg(long)]
        id: i64,
    },
}

/// Case file and sidecar of `case`: a case file with `case.notes.db`, or a case with exhibits
/// (ADR 0033) with its case index and `fall.notes.db` (the index must be up to date).
fn target(case: &Path) -> Result<(PathBuf, PathBuf), out::CliError> {
    use flown6_case::fall::{Fall, IndexPlan};
    if !flown6_case::fall::is_fall(case) {
        return Ok((case.to_path_buf(), flown6_case::store::default_notes(case)));
    }
    let f = Fall::open(case).map_err(input)?;
    super::settle_annotations(&f)?;
    match f.index_plan() {
        IndexPlan::Fresh if !f.manifest.exhibits.is_empty() => {
            Ok((f.current_index(), f.notes_path()))
        }
        IndexPlan::Fresh => Err(input(anyhow::anyhow!(
            "The case {} has no exhibits",
            case.display()
        ))),
        IndexPlan::Append(_) | IndexPlan::Rebuild(_) => Err(input(anyhow::anyhow!(
            "The case index of {} is not up to date; run `flowN6 fall index {}` first",
            case.display(),
            case.display()
        ))),
    }
}

/// Case file (read-only, sidecar attached as `notes`) and sidecar for writing.
fn open(case: &Path) -> Result<(rusqlite::Connection, Notes), out::CliError> {
    let (case, sidecar) = target(case)?;
    let case = case.as_path();
    flown6_case::check_case(case).map_err(input)?;
    let notes = Notes::open_unbound(&sidecar).map_err(input)?;
    let conn = flown6_case::open_read_only(case).map_err(input)?;
    conn.execute(
        "ATTACH DATABASE ?1 AS notes",
        [sidecar.to_string_lossy().as_ref()],
    )
    .map_err(input)?;
    Ok((conn, notes))
}

fn author() -> String {
    super::author_or(None, "Examiner")
}

/// SHA-256 of the case file the hits are recorded against (read in full: once per command,
/// not per list).
fn case_sha(case: &Path) -> Result<Option<String>, out::CliError> {
    Ok(flown6_case::file_sha256(&target(case)?.0).ok())
}

fn run_match(sha: Option<&str>, conn: &rusqlite::Connection, notes: Notes, id: i64) -> CliResult {
    let notes = Mutex::new(notes);
    let with_notes = |f: &mut dyn FnMut(&Notes) -> flown6_case::Result<()>| {
        let g = notes.lock().unwrap_or_else(|e| e.into_inner());
        f(&g)
    };
    let progress = |n: u64| {
        out::progress(&format!("List {id}: {n} entries read"));
        false
    };
    let l = lists::run_match(conn, &with_notes, id, sha, &progress).map_err(input)?;
    out::progress(&format!(
        "List {} “{}”: {} files, {} records hit",
        l.id, l.name, l.file_hits, l.hits
    ));
    Ok(())
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.action {
        Action::Add {
            case,
            name,
            file,
            kind,
            policy,
            format,
            no_match,
        } => {
            let kind = Kind::parse(&kind)
                .ok_or_else(|| input(anyhow::anyhow!("--kind: hash, keyword or pdq")))?;
            let policy = Policy::parse(&policy)
                .ok_or_else(|| input(anyhow::anyhow!("--policy: alert, known or block")))?;
            let format = match format.as_str() {
                "auto" => None,
                f => Some(Format::parse(f).ok_or_else(|| {
                    input(anyhow::anyhow!("--format: auto, lines, csv, nsrl or vics"))
                })?),
            };
            let (conn, notes) = open(&case)?;
            let src = lists::read_list_file(kind, format, &file).map_err(input)?;
            let l = lists::create_from_source(&notes, &name, kind, policy, &src, &author())
                .map_err(input)?;
            if let Some(p) = &src.summary
                && p.rejected > 0
            {
                out::progress(&format!("{} lines rejected", p.rejected));
            }
            if !no_match {
                run_match(case_sha(&case)?.as_deref(), &conn, notes, l.id)?;
            }
            let (_, notes) = open(&case)?;
            let l = notes.list(l.id).map_err(internal)?;
            if json {
                return out::json("lists", &serde_json::json!({ "list": l }));
            }
            if let Some(l) = l {
                println!(
                    "List {} “{}” ({} entries): {} files, {} records",
                    l.id, l.name, l.entries, l.file_hits, l.hits
                );
            }
            Ok(())
        }
        Action::Match { case, id } => {
            let (conn, notes) = open(&case)?;
            let ids: Vec<i64> = match id {
                Some(i) => vec![i],
                None => notes
                    .lists()
                    .map_err(internal)?
                    .into_iter()
                    .map(|l| l.id)
                    .collect(),
            };
            drop(notes);
            let sha = case_sha(&case)?;
            for i in &ids {
                let (_, notes) = open(&case)?;
                run_match(sha.as_deref(), &conn, notes, *i)?;
            }
            let (_, notes) = open(&case)?;
            let all = notes.lists().map_err(internal)?;
            if json {
                return out::json("lists", &serde_json::json!({ "lists": all }));
            }
            print_lists(&all);
            Ok(())
        }
        Action::Show { case, id, limit } => {
            let (_, notes) = open(&case)?;
            match id {
                None => {
                    let all = notes.lists().map_err(internal)?;
                    if json {
                        return out::json("lists", &serde_json::json!({ "lists": all }));
                    }
                    print_lists(&all);
                }
                Some(id) => {
                    let l = notes
                        .list(id)
                        .map_err(internal)?
                        .ok_or_else(|| input(anyhow::anyhow!("The list {id} does not exist")))?;
                    let (m, truncated) = notes.value_matches(id, limit).map_err(internal)?;
                    if json {
                        return out::json(
                            "list-matches",
                            &serde_json::json!({ "list": l, "matches": m, "truncated": truncated }),
                        );
                    }
                    println!("List {} “{}” ({}, {})", l.id, l.name, l.kind, l.policy);
                    for v in &m {
                        println!(
                            "{}\t{} files\t{} records\t{}",
                            v.value,
                            v.files,
                            v.records,
                            v.label.as_deref().unwrap_or("")
                        );
                    }
                    if truncated {
                        println!("… more (--limit)");
                    }
                }
            }
            Ok(())
        }
        Action::Remove { case, id } => {
            let (_, notes) = open(&case)?;
            let l = notes
                .list(id)
                .map_err(internal)?
                .ok_or_else(|| input(anyhow::anyhow!("The list {id} does not exist")))?;
            notes.delete_list(id).map_err(internal)?;
            if json {
                return out::json("lists", &serde_json::json!({ "removed": id }));
            }
            println!("List {} “{}” removed", l.id, l.name);
            Ok(())
        }
    }
}

fn print_lists(all: &[lists::ListInfo]) {
    for l in all {
        println!(
            "{}\t{}\t{}\t{}\t{} entries\t{} files\t{} records\t{}",
            l.id, l.name, l.kind, l.policy, l.entries, l.file_hits, l.hits, l.status
        );
    }
}
