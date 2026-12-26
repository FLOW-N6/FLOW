//! `flowN6 export <case.db> --format jsonl|parquet|case|html --out <path>` – only reads the
//! case file (section 8). `jsonl`/`case` write a file, `parquet`/`html` a directory.
//!
//! Every finished export is logged in the activity log of the case's sidecar
//! (`export.<format>`, with the output path and its SHA-256) when the sidecar is writable; on a
//! read-only sidecar a warning says so and the export still counts.

use crate::out::{self, CliError, CliResult, input, internal};
use flown6_export::{ExportError, Format};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct Args {
    /// Case file (case.db).
    pub case: PathBuf,
    /// jsonl | parquet | case | html
    #[arg(long)]
    pub format: String,
    /// Target: file for jsonl/case (existing directory → artifacts.jsonl/case.jsonld inside it),
    /// directory for parquet/html.
    #[arg(long)]
    pub out: PathBuf,
    /// html only: copy media up to this size per file, above that only hash and path.
    #[arg(long, default_value = "50M")]
    pub max_media_size: String,
    /// Replace an existing target (file for jsonl/case) or write into a non-empty directory
    /// (parquet/html). Without this option the export ends with an input error before
    /// anything is written.
    #[arg(long)]
    pub overwrite: bool,
    /// case only: also export the examiner's tags and comments from the sidecar as
    /// `uco-core:Annotation` objects on the annotated artifacts. Default: off, the bundle then
    /// holds no examiner opinion.
    #[arg(long)]
    pub annotations: bool,
}

/// Sidecar of what is exported: the case's own (`<case>.notes.db`), or for a case with exhibits
/// the case folder's.
fn sidecar_of(case: &Path, fall: Option<&Path>) -> PathBuf {
    match fall.and_then(|d| flown6_case::fall::Fall::open(d).ok()) {
        Some(f) => f.notes_path(),
        None => flown6_case::store::default_notes(case),
    }
}

/// SHA-256 that identifies the export: the file itself (jsonl/case), otherwise its checksum file
/// (`SHA256SUMS.txt` of the Parquet or HTML directory), which lists every file with its hash.
fn export_digest(path: &Path) -> Option<String> {
    flown6_case::file_sha256(path).ok()
}

/// Activity entry `export.<format>` in the sidecar of the exported case (decision annotate-14):
/// output path and SHA-256. Not writable (read-only medium, sidecar of a package): a warning, the
/// export stays valid.
fn log_export(
    sidecar: &Path,
    fall: Option<&Path>,
    case_sha256: &str,
    format: &str,
    out_path: &Path,
    digest: Option<(String, &Path)>,
    annotations: bool,
) {
    let result = (|| -> Result<(), String> {
        let notes = match fall {
            Some(d) => flown6_case::fall::Fall::open(d)
                .and_then(|f| f.notes())
                .map_err(|e| {
                    flown6_log::report_any!(e);
                    e.to_string()
                })?,
            None if sidecar.is_file() => {
                flown6_case::notes::Notes::open_unbound(sidecar).map_err(|e| {
                    flown6_log::report_any!(e);
                    e.to_string()
                })?
            }
            None => flown6_case::notes::Notes::open(sidecar, case_sha256).map_err(|e| {
                flown6_log::report_any!(e);
                e.to_string()
            })?,
        };
        let mut detail = format!("{format} to {}", out_path.display());
        if let Some((sha, of)) = &digest {
            if of == &out_path {
                detail.push_str(&format!("; SHA-256 {sha}"));
            } else {
                detail.push_str(&format!("; SHA-256 {sha} ({})", of.display()));
            }
        }
        detail.push_str(&format!("; case file SHA-256 {case_sha256}"));
        if annotations {
            detail.push_str("; with tags and comments");
        }
        notes
            .log(
                &super::author_or(None, "flowN6"),
                &format!("export.{format}"),
                Some(&out_path.display().to_string()),
                Some(&detail),
            )
            .map_err(|e| {
                flown6_log::report_any!(e);
                e.to_string()
            })
    })();
    if let Err(e) = result {
        out::progress(&format!(
            "Warning: the export is not recorded in the activity log of {} ({e})",
            sidecar.display()
        ));
    }
}

/// Target the export actually writes, and whether it is already occupied: an existing file
/// (jsonl/case) or a non-empty directory (parquet/html).
fn occupied_target(format: &str, out: &Path) -> Option<PathBuf> {
    let file = |name: &str| {
        if out.is_dir() {
            out.join(name)
        } else {
            out.to_path_buf()
        }
    };
    match format {
        "jsonl" | "case" => {
            let t = file(if format == "jsonl" {
                "artifacts.jsonl"
            } else {
                "case.jsonld"
            });
            std::fs::symlink_metadata(&t).is_ok().then_some(t)
        }
        _ => match std::fs::read_dir(out) {
            Ok(mut d) => d.next().is_some().then(|| out.to_path_buf()),
            // Not a directory, but present (file): the export reports that itself.
            Err(_) => None,
        },
    }
}

/// CASE check of the fixture run (check 4, second part); the check itself lives in
/// `flown6-export` and is shared with the agent tools' staged validation.
pub fn append_case_check(rep: &mut flown6_engine::validate::ValidationReport) {
    let Some(case) = rep.fixture_case.clone() else {
        return;
    };
    let c = flown6_export::check_fixture_case(&case);
    rep.push(flown6_engine::validate::CheckResult {
        check: "case",
        passed: c.passed,
        issues: c.issues,
        details: c.details,
    });
}

/// HTML export (section 7) belongs to `flown6-view`.
/// Static viewer with sql.js (section 7): `index.html`, `case.db`, `media/`.
fn export_html(
    case: &Path,
    out: &Path,
    max_media_size: u64,
    json: bool,
    sidecar: &Path,
) -> CliResult {
    let opts = flown6_view::HtmlExportOptions {
        max_media_bytes: max_media_size,
        ..Default::default()
    };
    let r = flown6_view::export_html(case, out, opts).map_err(|e| {
        flown6_log::report_any!(e);
        match e {
            flown6_view::ViewError::Input(m) => input(anyhow::anyhow!(m)),
            flown6_view::ViewError::Case(e) => input(e),
            // Read-only target, disk full …: a matter of the environment, not a bug.
            flown6_view::ViewError::Io(e) => input(anyhow::anyhow!(
                "Writing the export to {} failed: {e}",
                out.display()
            )),
            other => internal(other),
        }
    })?;
    for h in &r.media_too_large {
        out::progress(&format!("Medium above the limit, only hash and path: {h}"));
    }
    for h in &r.media_damaged {
        out::progress(&format!(
            "Warning: medium in the media store does not match its SHA-256, not exported: {h}"
        ));
    }
    log_export(
        sidecar,
        None,
        &r.case_sha256,
        "html",
        out,
        export_digest(&r.manifest).map(|s| (s, r.manifest.as_path())),
        false,
    );
    if json {
        return out::json("export", &r);
    }
    println!("HTML viewer exported to {}", r.index.display());
    println!(
        "  case.db (sha256 {}), {} media ({} bytes) copied, {} too large, {} missing, {} blocked, {} damaged",
        r.case_sha256,
        r.media_copied,
        r.media_bytes,
        r.media_too_large.len(),
        r.media_missing.len(),
        r.media_blocked.len(),
        r.media_damaged.len()
    );
    println!("  Checksums: {}", r.manifest.display());
    if !r.media_missing.is_empty() {
        println!("  Note: missing media are not in the media store – run `flowN6 extract` first.");
    }
    println!(
        "  Note: some browsers do not load case.db from file:// – then drag case.db into the window."
    );
    Ok(())
}

fn classify(e: ExportError, out: &Path) -> CliError {
    match e {
        // A case file that cannot be read (even once rescued) is an input error.
        ExportError::Case(_) | ExportError::Output(_) => input(e),
        // Read-only target, disk full …: a matter of the environment, not a bug.
        ExportError::Io(e) => input(anyhow::anyhow!(
            "Writing the export to {} failed: {e}",
            out.display()
        )),
        other => internal(other),
    }
}

/// A case folder with exhibits (ADR 0033) exports its case index, as long as it is up to date.
fn fall_index(dir: &Path, format: &str, annotations: bool) -> Result<PathBuf, CliError> {
    use flown6_case::fall::{Fall, IndexPlan};
    if format == "html" {
        return Err(input(anyhow::anyhow!(
            "{} is a case with exhibits; the HTML export takes a single case file (e.g. the case file of one exhibit)",
            dir.display()
        )));
    }
    let f = Fall::open(dir).map_err(input)?;
    if annotations {
        super::settle_annotations(&f)?;
    }
    match f.index_plan() {
        IndexPlan::Fresh if !f.manifest.exhibits.is_empty() => Ok(f.current_index()),
        IndexPlan::Fresh => Err(input(anyhow::anyhow!(
            "The case {} has no exhibits",
            dir.display()
        ))),
        IndexPlan::Append(_) | IndexPlan::Rebuild(_) => Err(input(anyhow::anyhow!(
            "The case index of {} is not up to date; run `flowN6 fall index {}` first",
            dir.display(),
            dir.display()
        ))),
    }
}

pub fn run(mut a: Args, json: bool) -> CliResult {
    let max_media = super::parse_size(&a.max_media_size).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!(e))
    })?;
    if a.annotations && a.format != "case" {
        return Err(input(anyhow::anyhow!(
            "--annotations only applies to --format case"
        )));
    }
    let fall_dir = flown6_case::fall::is_fall(&a.case).then(|| a.case.clone());
    if fall_dir.is_some() {
        a.case = fall_index(&a.case, &a.format, a.annotations)?;
    }
    let sidecar = sidecar_of(&a.case, fall_dir.as_deref());
    if !a.case.is_file() {
        return Err(input(anyhow::anyhow!(
            "Case file not found: {}",
            a.case.display()
        )));
    }
    if !a.overwrite
        && matches!(a.format.as_str(), "jsonl" | "case" | "parquet" | "html")
        && let Some(t) = occupied_target(&a.format, &a.out)
    {
        let what = if t.is_dir() {
            "is not empty; existing files would be replaced"
        } else {
            "already exists and would be replaced"
        };
        return Err(input(anyhow::anyhow!(
            "The export target {} {what}. Please choose another target or specify --overwrite.",
            t.display()
        )));
    }
    // Ctrl+C: remove what was half written (exit 3), see `cancel::cleanup_on_cancel`.
    let _cleanup = crate::cancel::cleanup_on_cancel(vec![crate::cancel::Target::Path(
        match a.format.as_str() {
            "jsonl" | "case" if a.out.is_dir() => a.out.join(if a.format == "jsonl" {
                "artifacts.jsonl"
            } else {
                "case.jsonld"
            }),
            _ => a.out.clone(),
        },
    )]);
    if a.format == "html" {
        // The target must not hit the case file, sidecar or media store (case.db is in the target).
        flown6_export::check_out_path(&a.case, &a.out).map_err(|e| {
            flown6_log::report_any!(e);
            classify(e, &a.out)
        })?;
        flown6_export::check_out_path(&a.case, &a.out.join("case.db")).map_err(|e| {
            flown6_log::report_any!(e);
            classify(e, &a.out)
        })?;
        return export_html(&a.case, &a.out, max_media, json, &sidecar);
    }
    let f = a.format.as_str();
    let report = match Format::parse(f) {
        Some(format) => flown6_export::export_with(
            &a.case,
            format,
            &a.out,
            a.annotations.then_some(sidecar.as_path()),
        )
        .map_err(|e| {
            flown6_log::report_any!(e);
            classify(e, &a.out)
        })?,
        None => {
            return Err(input(anyhow::anyhow!(
                "unknown format `{f}` (jsonl, parquet, case, html)"
            )));
        }
    };
    for w in &report.warnings {
        out::progress(&format!("Warning: {w}"));
    }
    // A file export is identified by its own hash; a directory by its checksum file.
    let digest = match (&report.format, &report.manifest) {
        (flown6_export::Format::Parquet, Some(m)) => export_digest(m).map(|s| (s, m.as_path())),
        _ => report
            .files
            .first()
            .map(|f| (f.sha256.clone(), f.path.as_path())),
    };
    log_export(
        &sidecar,
        fall_dir.as_deref(),
        &report.case_sha256,
        report.format.as_str(),
        &report.out,
        digest,
        a.annotations,
    );
    if json {
        return out::json("export", &report);
    }
    println!(
        "{} artifacts exported as {} to {}",
        report.artifacts,
        report.format.as_str(),
        report.out.display()
    );
    println!("  Case file SHA-256 {}", report.case_sha256);
    for f in &report.files {
        println!("  {}  {} ({} rows)", f.sha256, f.path.display(), f.rows);
    }
    if let Some(m) = &report.manifest {
        println!("  Checksums: {}", m.display());
    }
    if let Some(c) = &report.annotations {
        println!(
            "  Examiner annotations: {} ({} tag assignments, {} comments)",
            c.annotations, c.tag_assignments, c.comments
        );
    }
    Ok(())
}
