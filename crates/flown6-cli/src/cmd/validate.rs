use crate::out::{self, CliResult, input, validation};
use flown6_engine::validate::{ValidateOptions, ValidationReport, validate};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct Args {
    /// Description files (YAML) or directories; without a value all in the catalog.
    pub files: Vec<PathBuf>,
    /// Catalog directory; without a value the nearest `catalog/` above the file or FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Writes the computed catalog level into the files first (`requires:`, ADR 0078): inserts,
    /// changes or removes only that line, everything else stays as it is.
    #[arg(long)]
    pub fix_requires: bool,
}

/// Sets `requires:` in a description file to the computed level. `Ok(Some(level))` if the file
/// was changed, `Ok(None)` if it was already right or cannot be parsed (validation reports that).
pub fn fix_requires(file: &Path) -> std::io::Result<Option<u32>> {
    let yaml = std::fs::read_to_string(file)?;
    let Ok(d) = flown6_catalog::parse_yaml(&yaml) else {
        return Ok(None);
    };
    let level = flown6_catalog::level::required_level(&d);
    let fixed = flown6_catalog::level::set_requires(&yaml, level);
    if fixed == yaml {
        return Ok(None);
    }
    std::fs::write(file, fixed)?;
    Ok(Some(level))
}

/// Validates a file; schema errors while loading become a failed report.
pub fn validate_file(file: &Path, root: &Path, enforce_path: bool) -> ValidationReport {
    let tpl = flown6_catalog::third_party_licenses(root);
    match flown6_catalog::load_file(file) {
        Ok(loaded) => {
            let mut rep = validate(
                &loaded,
                &ValidateOptions {
                    catalog_root: root,
                    enforce_path,
                    third_party_licenses: tpl.as_deref(),
                },
            );
            crate::cmd::export::append_case_check(&mut rep);
            rep
        }
        Err(e) => {
            let issues = match e {
                flown6_catalog::CatalogError::Invalid { issues, .. } => issues,
                other => vec![flown6_catalog::Issue::new("schema", "", other.to_string())],
            };
            let mut rep = ValidationReport::failed(file, issues);
            // Also when the loader gave no single issue: a file that does not load fails.
            rep.passed = false;
            rep
        }
    }
}

pub fn run(a: Args, json: bool) -> CliResult {
    let files: Vec<PathBuf> = if a.files.is_empty() {
        // Without a flag or FLOWN6_CATALOG, a `catalog/` in the working directory is used.
        let root = match super::catalog_path(a.catalog.clone()) {
            Ok(r) => r,
            Err(e) => match Path::new("catalog") {
                c if c.join("schema").join("description.v1.json").is_file() => c.to_path_buf(),
                _ => return Err(e),
            },
        };
        description_files(&root.join("descriptions"))?
    } else {
        // A directory stands for all description files below it (also a catalog root).
        let mut v = Vec::new();
        for f in &a.files {
            if f.is_dir() {
                let d = f.join("descriptions");
                v.extend(description_files(if d.is_dir() { &d } else { f })?);
            } else {
                v.push(f.clone());
            }
        }
        v
    };
    if files.is_empty() {
        return Err(input(anyhow::anyhow!("no description files found")));
    }
    // First, sequentially: inputs, `--fix-requires` (writes the files) and the catalog of every
    // file – an input error stops before any validation.
    let mut jobs = Vec::with_capacity(files.len());
    for f in &files {
        if !f.is_file() {
            return Err(input(anyhow::anyhow!("File not found: {}", f.display())));
        }
        let fixed = if a.fix_requires {
            fix_requires(f).map_err(|e| {
                flown6_log::report_any!(e);
                input(anyhow::anyhow!("{}: {e}", f.display()))
            })?
        } else {
            None
        };
        if let Some(level) = fixed
            && !json
        {
            if level <= 1 {
                println!("FIXED {}: `requires` removed (level 1)", f.display());
            } else {
                println!("FIXED {}: requires: {level}", f.display());
            }
        }
        let root = match a
            .catalog
            .clone()
            .or_else(|| flown6_catalog::find_catalog_root(f))
            .or_else(crate::env_catalog)
        {
            Some(r) => r,
            None => {
                return Err(input(anyhow::anyhow!(
                    "{}: no catalog directory found (--catalog)",
                    f.display()
                )));
            }
        };
        let enforce = std::fs::canonicalize(f)
            .ok()
            .zip(std::fs::canonicalize(root.join("descriptions")).ok())
            .is_some_and(|(f, d)| f.starts_with(d));
        jobs.push((f.clone(), root, enforce, fixed));
    }
    // Then in parallel (every file is independent; a fixture run is small and mostly waits on
    // the file system), output in the order of the files.
    let mut failed = 0;
    let total = jobs.len();
    let progress = Progress::new(total);
    let mut print = |(_, _, _, fixed): &(PathBuf, PathBuf, bool, Option<u32>),
                     rep: ValidationReport|
     -> CliResult {
        if !rep.passed {
            failed += 1;
        }
        progress.step();
        if json {
            // `--fix-requires`: a changed file says so (`requires_fixed`: the level written;
            // 1 = the line was removed). Additive field, absent for unchanged files.
            let mut v = serde_json::to_value(&rep).map_err(crate::out::internal)?;
            if let (Some(level), Some(m)) = (fixed, v.as_object_mut()) {
                m.insert("requires_fixed".into(), (*level).into());
            }
            out::jsonl(&v)
        } else {
            println!(
                "{} {}",
                if rep.passed { "PASS" } else { "FAIL" },
                rep.id.as_deref().unwrap_or(&rep.file)
            );
            for c in &rep.checks {
                // A passed check with issues carries warnings (e.g. `magnitude`).
                let mark = match (c.passed, c.issues.is_empty()) {
                    (false, _) => "!!",
                    (true, false) => "warn",
                    (true, true) => "ok",
                };
                println!("  [{mark}] {}", c.check);
                for i in &c.issues {
                    println!("      {i}");
                }
            }
            Ok(())
        }
    };
    in_parallel(
        &jobs,
        |(f, root, enforce, _)| validate_file(f, root, *enforce),
        |job, rep| print(job, rep),
    )?;
    progress.done();
    if failed > 0 {
        return Err(validation(anyhow::anyhow!(
            "{failed} of {} description files failed",
            files.len()
        )));
    }
    Ok(())
}

/// Workers for [`in_parallel`]: half the cores (every fixture run has a few threads of its own),
/// at most 16, `FLOWN6_THREADS` if set.
fn validate_workers(jobs: usize) -> usize {
    let n = std::env::var("FLOWN6_THREADS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get)
                .div_ceil(2)
                .min(16)
        });
    n.clamp(1, jobs.max(1))
}

/// Runs `work` for every job on several threads and hands the results to `done` in the order
/// of `jobs` (as soon as the next one in order is ready). An error of `done` stops handing out
/// new jobs.
fn in_parallel<J: Sync, R: Send>(
    jobs: &[J],
    work: impl Fn(&J) -> R + Sync,
    mut done: impl FnMut(&J, R) -> CliResult,
) -> CliResult {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let (tx, rx) = std::sync::mpsc::channel::<(usize, R)>();
    std::thread::scope(|scope| {
        for _ in 0..validate_workers(jobs.len()) {
            let tx = tx.clone();
            let (next, stop, work) = (&next, &stop, &work);
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    if tx.send((i, work(job))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut pending = std::collections::BTreeMap::new();
        let mut want = 0;
        let mut result = Ok(());
        for (i, r) in rx {
            pending.insert(i, r);
            while let Some(r) = pending.remove(&want) {
                if result.is_ok() {
                    result = done(&jobs[want], r);
                    if result.is_err() {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                want += 1;
            }
        }
        result
    })
}

/// Progress of a long validation on stderr: in a terminal one self-overwriting line, otherwise a
/// line every 10 s (the results themselves go to stdout).
struct Progress {
    total: usize,
    count: std::cell::Cell<usize>,
    tty: bool,
    start: std::time::Instant,
    last: std::cell::Cell<std::time::Instant>,
}

impl Progress {
    fn new(total: usize) -> Progress {
        use std::io::IsTerminal;
        let now = std::time::Instant::now();
        Progress {
            total,
            count: std::cell::Cell::new(0),
            tty: std::io::stderr().is_terminal(),
            start: now,
            last: std::cell::Cell::new(now),
        }
    }

    fn step(&self) {
        let n = self.count.get() + 1;
        self.count.set(n);
        // A handful of files needs no progress.
        if self.total < 20 {
            return;
        }
        let every = if self.tty {
            std::time::Duration::from_millis(250)
        } else {
            std::time::Duration::from_secs(10)
        };
        if self.last.get().elapsed() >= every || n == self.total {
            self.last.set(std::time::Instant::now());
            let line = format!(
                "validated {n} of {} description files ({:.0} s)",
                self.total,
                self.start.elapsed().as_secs_f64()
            );
            if self.tty {
                eprint!("\r\x1b[2K{line}");
            } else {
                eprintln!("{line}");
            }
        }
    }

    fn done(&self) {
        if self.tty && self.total >= 20 {
            eprintln!();
        }
    }
}

/// Description files below a directory (the same selection a run loads: `*.yaml` and `*.yml`).
fn description_files(dir: &Path) -> Result<Vec<PathBuf>, crate::out::CliError> {
    flown6_catalog::description_files(dir).map_err(input)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    /// Results arrive in the order of the jobs, whatever order the workers finish in.
    #[test]
    fn parallel_results_keep_their_order() {
        let jobs: Vec<u64> = (0..40).collect();
        let mut seen = vec![];
        super::in_parallel(
            &jobs,
            |j| {
                std::thread::sleep(std::time::Duration::from_millis((40 - j) % 7));
                j * 2
            },
            |j, r| {
                assert_eq!(r, j * 2);
                seen.push(*j);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(seen, jobs);
    }
}
