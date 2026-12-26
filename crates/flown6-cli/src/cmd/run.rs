use crate::out::{self, CliResult, input, internal, validation};
use flown6_engine::systems::KeyKind;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Image: directory, tar/zip, raw/dd, E01, AFF4, AD1 (logical image), VMDK/VHD/VHDX/VDI/QCOW2, iTunes or adb backup.
    #[arg(long)]
    pub image: PathBuf,
    /// Catalog directory (`catalog/`); default from FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Target case file. Its run report goes next to it: `run.json` for `case.db`,
    /// `<name>.run.json` for any other name (with `<name>.errors.jsonl`). If the case file already
    /// exists, the run stops at once (see `--overwrite`).
    #[arg(long)]
    pub out: PathBuf,
    /// Replace an existing case file at `--out` after a successful run. Without this option the
    /// run ends with an input error before anything is read or written.
    #[arg(long)]
    pub overwrite: bool,
    /// With `--overwrite`: also replace a case file whose run report names a different image
    /// (other path and kind, or other hashes stored in the container). Its sidecar's tags and
    /// comments are kept and then refer to the records of the new image; the replacement is
    /// logged as `case.replace`. Without this option such a run ends with an input error before
    /// anything is read.
    #[arg(long)]
    pub replace_different_image: bool,
    /// Also hash the whole image and compare it with the hashes an E01/Ex01 or AFF4 container
    /// stores (as `flowN6 image verify` does). Reads the image once more; the result is in the
    /// run report (`image.stored_hashes_check`) and the summary, a mismatch or damage counts as a
    /// notice while reading the image (`--strict`). Default: off.
    #[arg(long)]
    pub verify_stored_hashes: bool,
    /// Only these description files (id), repeatable.
    #[arg(long)]
    pub only: Vec<String>,
    /// Only description files of this platform (android, ios, macos, windows, linux), repeatable.
    #[arg(long)]
    pub platform: Vec<String>,
    /// Android keystore for extraction; recorded with SHA-256 in run.json.
    #[arg(long)]
    pub keystore: Option<PathBuf>,
    /// iOS keychain for extraction; recorded with SHA-256 in run.json.
    #[arg(long)]
    pub keychain: Option<PathBuf>,
    /// Exit code 2 on conversion or file errors, on files with uncovered structure (no variant
    /// fits) and on notices while reading the image (unreadable ranges read as zeros,
    /// incomplete segment series, partitions or file systems left out, format not supported).
    #[arg(long)]
    pub strict: bool,
    /// After the run: create embeddings for search by meaning with the service from the AI
    /// settings (ADR 0080; same as `flowN6 embed <case>`). A failure does not fail the run.
    #[arg(long)]
    pub embed: bool,
    /// With `--embed`: approve, for the new case, sending its texts and thumbnails to a cloud
    /// embedding service (recorded in the sidecar and the activity log). Not needed for a service
    /// in the own network.
    #[arg(long, requires = "embed")]
    pub approve_cloud: bool,
    /// Hash algorithms for every file, combinable: `sha256`, `md5`, `sha1` (e.g. `md5,sha1`).
    /// SHA-256 is always computed. Default: sha256,md5.
    #[arg(long, env = "FLOWN6_HASH", default_value = "sha256,md5", value_parser = parse_hash)]
    pub hash: flown6_image::HashAlgos,
    /// No effect (formerly: no hash over the whole image). The image is no longer hashed.
    #[arg(long, hide = true)]
    pub no_image_hash: bool,
    /// Worker threads for hashing, extraction and thumbnails; 0 = automatic (90 % of the cores,
    /// at most 2 on hard disks, 8 on network drives). The case file is byte-identical
    /// regardless.
    #[arg(long, env = "FLOWN6_THREADS", default_value_t = 0)]
    pub threads: usize,
    /// Search unallocated space for files (carving: images, videos, documents, archives,
    /// SQLite). Only files whose end follows from their structure; they appear under
    /// `[deleted]/carved/…`. Only for disk images; makes the run longer.
    #[arg(long)]
    pub carve: bool,
    /// Like `--carve`, plus incomplete files (header present, end missing or structure
    /// breaks off) under `[deleted]/carved-fragment/…`.
    #[arg(long)]
    pub carve_fragments: bool,
    /// Do not create thumbnails for documents (first page of PDFs via pdfium, embedded
    /// previews from Office/OpenDocument files). Default: thumbnails on.
    #[arg(long, env = "FLOWN6_NO_DOC_PREVIEWS", value_parser = clap::builder::FalseyValueParser::new())]
    pub no_doc_previews: bool,
    /// Content index for the content filter (ADR 0067): `on`, `off`, or `auto` (default: built
    /// from 1,000,000 records on; about as large as the record data again).
    #[arg(long, value_parser = ["on", "off", "auto"], default_value = "auto")]
    pub content_index: String,
    /// Full-text search finds German spelling variants of each other: Grüße, Grüsse and Gruesse
    /// (ß/ss, ä/ae, ö/oe, ü/ue). Changes the full-text index of the case file (other SQLite
    /// programs cannot read that one table). Default: off.
    #[arg(long, env = "FLOWN6_FTS_FOLD", value_parser = clap::builder::FalseyValueParser::new())]
    pub fts_fold: bool,
    /// Do not load local descriptions from FLOW Identify (`catalog-local.json`, ADR 0060).
    #[arg(long, env = "FLOWN6_NO_LOCAL_CATALOG", value_parser = clap::builder::FalseyValueParser::new())]
    pub no_local_catalog: bool,
    /// Do not load own importers (`importer/` next to the program and in the configuration
    /// folder, `FLOWN6_IMPORTERS`; ADR 0089).
    #[arg(long, env = "FLOWN6_NO_IMPORTERS", value_parser = clap::builder::FalseyValueParser::new())]
    pub no_importers: bool,
    /// Also load local descriptions that are still `pending` (validated, not yet verified on the
    /// device). Default: only `verified` and `shared` ones; `deviation` and `not_possible` never.
    #[arg(long, env = "FLOWN6_LOCAL_PENDING", value_parser = clap::builder::FalseyValueParser::new())]
    pub local_pending: bool,
    /// Configuration folder with `catalog-local.json` (default as in FLOW Explore).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Run without a supervised child process (ADR 0065). Default: the run is a child process;
    /// if it crashes on broken data, it restarts without the culprit artifact.
    #[arg(long, env = "FLOWN6_NO_ISOLATION", value_parser = clap::builder::FalseyValueParser::new())]
    pub no_supervise: bool,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

/// Was the program called as `flowN6 [global options] run …`? Only then can the run be
/// restarted as a child with the same arguments (not e.g. from `image create --then-run`).
fn invoked_as_run() -> bool {
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        let s = a.to_string_lossy();
        if s == "--unlock" {
            args.next();
        } else if !s.starts_with('-') {
            return s == "run";
        }
    }
    false
}

/// How often a crashed run restarts.
const MAX_RESTARTS: u32 = 12;

/// Environment variable in the supervised child: stdin is the parent process's lifeline.
pub(crate) const ENV_LIFELINE: &str = "FLOWN6_GUARD_LIFELINE";
/// How long a run may still stop in an orderly way after the parent process has ended.
const LIFELINE_GRACE: std::time::Duration = std::time::Duration::from_secs(20);
/// Environment variable in the supervised child from the second attempt on: the target was
/// checked on the first attempt; a case file left behind by the crashed attempt itself is not
/// a foreign one.
const ENV_RESTART: &str = "FLOWN6_GUARD_RESTART";

/// In the supervised child: if the parent process ends or passes on a cancellation (EOF on
/// stdin), the run stops – first in an orderly way via the engine's cancel signal `flag`, after
/// a grace period hard (the status file then says `cancelled`, not `running`). No effect outside
/// a supervised child.
fn watch_lifeline(
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    tracker: std::sync::Weak<flown6_view::runs::Tracker>,
) {
    use std::io::Read;
    use std::sync::atomic::Ordering;
    if !flown6_guard::supervised() || std::env::var_os(ENV_LIFELINE).is_none() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("flown6-lifeline".into())
        .spawn(move || {
            let mut buf = [0u8; 64];
            let mut stdin = std::io::stdin().lock();
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            flag.store(true, Ordering::Relaxed);
            std::thread::sleep(LIFELINE_GRACE);
            if let Some(t) = tracker.upgrade() {
                t.finish(
                    "cancelled",
                    None,
                    Some(crate::out::EXIT_ABORT),
                    Some("cancelled; stopped hard after the grace period".into()),
                );
            }
            // Intended cancellation, not a crash: a supervisor that is still alive does not restart.
            flown6_guard::clean_exit();
            std::process::exit(crate::out::EXIT_ABORT);
        })
        .ok();
}

/// Leftovers of a hard-killed child: `<out>.partial` with its SQLite journals (the engine writes
/// there and cleans up itself only on an orderly end).
fn remove_partial(out: &std::path::Path) {
    let mut name = out.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = name.clone();
        file.push(suffix);
        let _ = std::fs::remove_file(out.with_file_name(file));
    }
    flown6_engine::remove_stale_lock(out);
}

/// Folders above the case file that this run creates (outermost first); removed again, if
/// still empty, when the run is cancelled or fails.
struct CreatedDirs(Vec<std::path::PathBuf>);

impl CreatedDirs {
    fn of(out: &std::path::Path) -> CreatedDirs {
        let abs = std::path::absolute(out).unwrap_or_else(|_| out.to_path_buf());
        let mut v: Vec<std::path::PathBuf> = abs
            .ancestors()
            .skip(1)
            .take_while(|d| std::fs::symlink_metadata(d).is_err())
            .map(std::path::Path::to_path_buf)
            .collect();
        v.reverse();
        CreatedDirs(v)
    }

    /// Removes the created folders that are empty (innermost first).
    fn remove_empty(&self) {
        for d in self.0.iter().rev() {
            if std::fs::remove_dir(d).is_err() {
                break;
            }
        }
    }
}

/// Waits for the child. If the user requests cancellation (Ctrl+C, SIGTERM), the lifeline
/// closes: the child stops in an orderly way (and ends hard by itself after [`LIFELINE_GRACE`]).
fn wait_child(
    child: &mut std::process::Child,
    cancel: &std::sync::atomic::AtomicBool,
) -> std::io::Result<std::process::ExitStatus> {
    let mut lifeline = child.stdin.take();
    let mut pause = std::time::Duration::from_millis(1);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            lifeline.take();
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(std::time::Duration::from_millis(50));
    }
}

/// Runs this invocation as a supervised child process and returns its exit code.
fn supervise_self(out: &std::path::Path) -> Result<i32, crate::out::CliError> {
    let args = without_unlock(std::env::args_os().skip(1));
    supervise_args(&args, out)
}

/// The arguments without `--unlock VALUE` / `--unlock=VALUE`: the child gets the keys via
/// `FLOWN6_UNLOCK` (see [`supervise_args`]), not on its command line, where other users of the
/// machine could read them in the process list.
fn without_unlock(mut args: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let mut out = vec![];
    while let Some(a) = args.next() {
        if a == "--unlock" {
            args.next();
        } else if !a.to_string_lossy().starts_with("--unlock=") {
            out.push(a);
        }
    }
    out
}

/// Can a run execute as a supervised child process (not switched off, not already a child)?
pub(crate) fn can_supervise() -> bool {
    !std::env::var("FLOWN6_NO_ISOLATION").is_ok_and(|v| is_truthy(&v))
        && !flown6_guard::supervised()
}

/// The value of a switch in the environment, read like `--no-supervise` does (clap's
/// `FalseyValueParser`): `0`, `false`, `no`, `off` … and empty mean "off".
fn is_truthy(v: &str) -> bool {
    !matches!(
        v.to_ascii_lowercase().as_str(),
        "" | "n" | "no" | "f" | "false" | "off" | "0"
    )
}

/// Starts `flowN6 <args>` (a `run` invocation) as a supervised child process and returns its
/// exit code; after crashes it restarts without the culprit artifact (ADR 0065). Also used for
/// `image create --then-run`.
pub(crate) fn supervise_args(
    args: &[std::ffi::OsString],
    out: &std::path::Path,
) -> Result<i32, crate::out::CliError> {
    supervise_args_to(args, out, None)
}

/// Like [`supervise_args`]; with `stdout` the child's standard output goes into that file
/// (truncated per attempt, so it holds the output of the last one).
pub(crate) fn supervise_args_to(
    args: &[std::ffi::OsString],
    out: &std::path::Path,
    stdout: Option<&std::path::Path>,
) -> Result<i32, crate::out::CliError> {
    let exe = std::env::current_exe().map_err(internal)?;
    let label = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let files = flown6_guard::Supervised::temp(&label).map_err(input)?;
    let cancel = crate::cancel::begin();
    let created = CreatedDirs::of(out);
    let r = flown6_guard::supervise(
        &files,
        MAX_RESTARTS,
        &mut |attempt| {
            // After a cancellation nothing restarts.
            if crate::cancel::requested() {
                return Err(std::io::Error::other("cancelled"));
            }
            if attempt > 1 {
                eprintln!("flowN6: Restarting processing (attempt {attempt}) …");
            }
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(args)
                .env(ENV_LIFELINE, "1")
                .stdin(std::process::Stdio::piped());
            if attempt > 1 {
                cmd.env(ENV_RESTART, "1");
            }
            if let Some(p) = stdout {
                cmd.stdout(std::fs::File::create(p)?);
            }
            // Keys only via the environment (readable only by the same user), never as
            // arguments; stdin is the lifeline, so `password:-` is already resolved here.
            match super::unlock_specs() {
                [] => cmd.env_remove(super::ENV_UNLOCK),
                specs => cmd.env(super::ENV_UNLOCK, specs.join("\n")),
            };
            files.apply(&mut cmd);
            let mut child = cmd.spawn()?;
            // Lifeline: the write end stays open as long as this process lives. If it is ended
            // (kill, a caller's time limit, window closed), the child sees EOF and stops instead
            // of computing on as an orphaned process. Ctrl+C closes it too.
            wait_child(&mut child, &cancel)
        },
        &mut |crash| eprintln!("flowN6: {}", crash.summary()),
    );
    files.remove();
    // Cancelled by the user: exit 3, unless the run had just finished regularly
    // (then its exit code applies, see below).
    if crate::cancel::requested() && !matches!(&r, Ok(o) if o.clean) {
        remove_partial(out);
        created.remove_empty();
        eprintln!("flowN6: Run cancelled");
        return Ok(crate::out::EXIT_ABORT);
    }
    let o = r.map_err(internal)?;
    if o.aborted {
        remove_partial(out);
        created.remove_empty();
        eprintln!("flowN6: Processing ended from outside, no restart");
        return Ok(crate::out::EXIT_ABORT);
    }
    if o.clean {
        // Regular end, also with an error code of the child (input, validation, cancellation …).
        let code = o.status.code().unwrap_or(crate::out::EXIT_INTERNAL);
        if code != 0 {
            // Only needed if the child had to end hard after the grace period.
            remove_partial(out);
            created.remove_empty();
        }
        return Ok(code);
    }
    remove_partial(out);
    created.remove_empty();
    eprintln!(
        "flowN6: Processing abandoned after {} crashes",
        o.crashes.len()
    );
    Ok(crate::out::EXIT_INTERNAL)
}

/// Engine errors per CLI contract: image, case file (`--out`), catalog and I/O (including key
/// files) are input errors (1), a cancellation is 3; only the unexpected stays internal (4).
fn engine_error(e: flown6_engine::EngineError) -> crate::out::CliError {
    use flown6_engine::EngineError as E;
    match e {
        E::Image(_) | E::Case(_) | E::Catalog(_) | E::Io(_) => input(e),
        E::Cancelled => crate::out::abort(e),
        E::Other(_) => internal(e),
    }
}

/// Test hook (`FLOWN6_TEST_SLOW_PROGRESS_MS`): pause after every progress message so a test can
/// cancel a running run.
fn test_slow_progress() -> Option<std::time::Duration> {
    let ms = std::env::var("FLOWN6_TEST_SLOW_PROGRESS_MS").ok()?;
    ms.trim().parse().ok().map(std::time::Duration::from_millis)
}

fn parse_hash(s: &str) -> Result<flown6_image::HashAlgos, String> {
    flown6_image::HashAlgos::parse(s)
}

/// Error if the target case file already exists (also as a folder or dead symlink) and
/// `--overwrite` is missing.
fn check_out_free(out: &std::path::Path, overwrite: bool) -> CliResult {
    if overwrite || std::fs::symlink_metadata(out).is_err() {
        return Ok(());
    }
    Err(input(anyhow::anyhow!(
        "The case file {} already exists and would be replaced. Choose another target or pass --overwrite.",
        out.display()
    )))
}

pub fn run(a: Args, json: bool) -> CliResult {
    // The case file, `run.json`, the error log and the media store must never replace or
    // land inside the evidence – also not with `--overwrite`.
    super::check_not_evidence(&a.image, &a.out, "--out")?;
    // Before any work; not again in the restarted child (after a crash).
    if !(flown6_guard::supervised() && std::env::var_os(ENV_RESTART).is_some()) {
        check_out_free(&a.out, a.overwrite)?;
    }
    if a.out.is_dir() {
        return Err(input(anyhow::anyhow!(
            "--out {} is a folder; give the path of the case file (e.g. {})",
            a.out.display(),
            a.out.join("case.db").display()
        )));
    }
    if a.embed {
        let cfg = super::ai::cfg_dir(a.config_dir.clone());
        super::ai::check_embed_consent(&a.out, cfg.as_deref(), a.approve_cloud)?;
    }
    // A replacement by a run on another image, checked before anything is read: the path and
    // the hashes a container stores are known without opening the image (the engine checks again
    // with the kind once it is open).
    if !a.replace_different_image
        && let Some(old) = flown6_engine::image_identity_differs(
            &a.out,
            &flown6_engine::runner::ImageIdentity::of_path(&a.image),
        )
    {
        return Err(input(anyhow::anyhow!(
            "The case file {} was made from a different image ({old}); replacing it would leave its tags and comments on the records of {}. Choose another target, or pass --replace-different-image.",
            a.out.display(),
            flown6_case::store::canonical_path(&a.image).display()
        )));
    }
    if !a.no_supervise && !flown6_guard::supervised() && invoked_as_run() {
        let code = supervise_self(&a.out)?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    // Before the image is opened (carving, a large mail store take minutes): a second run into
    // the same `--out` fails at once. The engine run below uses this lock.
    // Folders `--out` needs are noted before the lock creates them, so a cancelled or failed run
    // removes them again.
    let created = CreatedDirs::of(&a.out);
    let mut target = Some(flown6_engine::lock_target(&a.out).map_err(engine_error)?);
    let root = super::catalog_path(a.catalog)?;
    let mut catalog = super::load_catalog(&root)?;
    if !a.no_local_catalog {
        super::add_local_catalog(&mut catalog, a.config_dir.clone(), a.local_pending);
    }
    if !a.no_importers {
        super::add_importers(&mut catalog, a.config_dir.clone());
    }
    // A mistyped id or platform would otherwise give a silently incomplete case.
    let unknown: Vec<&str> = a
        .only
        .iter()
        .filter(|o| !catalog.descriptions.iter().any(|d| &d.desc.id == *o))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(input(anyhow::anyhow!(
            "--only: unknown description file id: {}",
            unknown.join(", ")
        )));
    }
    let unknown: Vec<&str> = a
        .platform
        .iter()
        .filter(|p| {
            !catalog
                .descriptions
                .iter()
                .any(|d| d.desc.id.split('/').next() == Some(p.as_str()))
        })
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(input(anyhow::anyhow!(
            "--platform: no description files for: {}",
            unknown.join(", ")
        )));
    }
    let mut catalog = catalog.filter(&a.only);
    if !a.platform.is_empty() {
        catalog.descriptions.retain(|d| {
            a.platform
                .iter()
                .any(|p| d.desc.id.split('/').next() == Some(p))
        });
    }
    if catalog.descriptions.is_empty() {
        return Err(input(anyhow::anyhow!("no description files selected")));
    }
    for p in a.keystore.iter().chain(&a.keychain) {
        if !p.is_file() {
            return Err(input(anyhow::anyhow!(
                "Key file not found: {}",
                p.display()
            )));
        }
    }
    let carve = (a.carve || a.carve_fragments).then(|| flown6_image::CarveOptions {
        fragments: a.carve_fragments,
        threads: flown6_engine::resources::workers_for(a.threads, Some(&a.image)).0,
        ..Default::default()
    });
    // Cancellation: Ctrl+C/SIGTERM in this process or (in the supervised child) via the lifeline.
    let cancel = crate::cancel::begin();
    let opts = flown6_engine::RunOptions {
        created_at: None,
        hash_algos: a.hash,
        threads: a.threads,
        cancel: Some(cancel.arc()),
        skip_doc_previews: a.no_doc_previews,
        content_index: match a.content_index.as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        },
        fts_fold: a.fts_fold,
        // Canonical: the run report must name the image without the working folder of the call.
        image_label: flown6_case::store::canonical_path(&a.image)
            .display()
            .to_string(),
        write_report: true,
        allow_different_image: a.replace_different_image,
        verify_stored_hashes: a.verify_stored_hashes,
        // Checked at the start; a run that started without `--overwrite` must not replace a case
        // file another run wrote meanwhile. The restarted child after a crash may replace what
        // its own crashed attempt left (only a finished run writes `--out`).
        keep_existing: !a.overwrite
            && !(flown6_guard::supervised() && std::env::var_os(ENV_RESTART).is_some()),
        key_files: [
            (KeyKind::Keystore, a.keystore),
            (KeyKind::Keychain, a.keychain),
        ]
        .into_iter()
        .filter_map(|(k, p)| p.map(|p| (k, p)))
        .collect(),
        ..Default::default()
    };
    // Status file for FLOW (ADR 0014): `<config>/runs/<id>.json`.
    let tracker = std::sync::Arc::new(flown6_view::runs::Tracker::start(
        flown6_view::launcher::config_dir(&Default::default()).as_deref(),
        "cli",
        &a.image.display().to_string(),
        Some(&a.out.display().to_string()),
    ));
    watch_lifeline(cancel.arc(), std::sync::Arc::downgrade(&tracker));
    if carve.is_some() {
        tracker.phase("carve");
    }
    let image = super::open_image_opts(&a.image, carve, true, Some(cancel.arc()), &mut |m| {
        tracker.observe(m)
    })
    .map_err(|e| {
        flown6_log::report_any!(e);
        // Cancelled while opening (carving, volumes): exit 3 instead of "image not readable".
        if crate::cancel::requested() {
            tracker.finish("cancelled", None, Some(out::EXIT_ABORT), None);
            return crate::out::abort(anyhow::anyhow!("cancelled"));
        }
        tracker.finish("failed", None, Some(e.code), Some(e.error.to_string()));
        e
    })?;
    if (a.carve || a.carve_fragments) && image.carving().is_none() {
        // Otherwise the option would be ignored without a word.
        eprintln!(
            "Note: carving not applicable to {} – only disk images have unallocated space (not logical extractions such as zip, tar, folders or backups).",
            image.kind()
        );
    }
    tracker.set_descriptions(catalog.descriptions.iter().map(|d| d.desc.id.as_str()));
    tracker.phase("extract");
    let slow = test_slow_progress();
    let report = flown6_engine::run(&catalog, image.as_ref(), &a.out, &opts, &mut |m| {
        tracker.observe(m);
        out::progress(m);
        if let Some(d) = slow {
            std::thread::sleep(d);
        }
    })
    .map_err(|e| {
        flown6_log::report_any!(e);
        let e = engine_error(e);
        // The lock file lives in the created folder: release it first.
        drop(target.take());
        created.remove_empty();
        let state = if e.code == crate::out::EXIT_ABORT {
            "cancelled"
        } else {
            "failed"
        };
        tracker.finish(state, None, Some(e.code), Some(e.error.to_string()));
        e
    })?;
    let t = &report.totals;
    // Notices of the image access: parts of the evidence were not read (or read as zeros).
    let image_notices = report.image.warnings.len();
    let strict_failed = a.strict
        && (t.conversion_errors > 0
            || t.file_errors > 0
            || t.uncovered_files > 0
            || image_notices > 0);
    tracker.finish(
        "done",
        Some(t.artifacts),
        Some(if strict_failed {
            out::EXIT_VALIDATION
        } else {
            0
        }),
        None,
    );
    // Embeddings come after the case file is complete and never change it.
    let embedded = if a.embed {
        let cfg = super::ai::cfg_dir(a.config_dir.clone());
        match super::ai::embed_case(
            &a.out,
            cfg.as_deref(),
            None,
            None,
            false,
            None,
            a.approve_cloud,
        ) {
            Ok(sum) => Some(sum),
            Err(e) => {
                eprintln!("Warning: embeddings were not created: {}", e.error);
                None
            }
        }
    } else {
        None
    };
    if json {
        out::json("run", &report)?;
    } else {
        println!(
            "{} description files checked, {} matched, {} artifacts from {} files",
            t.descriptions_checked, t.descriptions_hit, t.artifacts, t.files_matched
        );
        println!(
            "{} conversion errors, {} file errors, {} files with uncovered structure, {} packages with untouched files",
            t.conversion_errors, t.file_errors, t.uncovered_files, t.packages_with_untouched_files
        );
        println!(
            "Case file: {} (sha256 {})",
            report.case.path, report.case.sha256
        );
        if let Some(c) = &report.image.stored_hashes_check {
            println!("{}", c.summary());
        }
        if image_notices > 0 {
            eprintln!(
                "Warning: the image was not read completely ({image_notices} notice(s) while reading, see above and errors.jsonl)"
            );
        }
        if report.image.files == 0 {
            eprintln!("Warning: no files could be read from the image; the case file is empty");
        }
        if let Some(sum) = &embedded {
            super::ai::print_embed_summary(sum);
        }
        // Compact (ADR 0065): up to 50 individual errors, otherwise grouped; everything in errors.jsonl.
        let problems = flown6_engine::problems(&report);
        let s = problems.summary();
        if s.total > 0 && s.total <= 50 {
            for r in &report.results {
                for f in &r.files {
                    if let Some(e) = &f.error {
                        eprintln!("Warning: {} on {}: {e}", r.id, f.path);
                    }
                    if let Some(u) = &f.uncovered {
                        eprintln!(
                            "Note: {} on {}: structure not covered: {}",
                            r.id, f.path, u.reason
                        );
                    }
                }
            }
        } else if s.total > 50 {
            eprintln!("{} errors and notices, grouped:", s.total);
            for l in s.lines(15) {
                eprintln!("  {l}");
            }
        }
        if s.total > 0 {
            eprintln!(
                "Error log: {}",
                flown6_engine::errors_log_path(&a.out).display()
            );
        }
    }
    if strict_failed {
        return Err(validation(anyhow::anyhow!(
            "--strict: {} conversion errors, {} file errors, {} files with uncovered structure, {} notice(s) while reading the image",
            t.conversion_errors,
            t.file_errors,
            t.uncovered_files,
            image_notices
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn isolation_switch_is_read_like_the_option() {
        for v in ["", "0", "false", "No", "OFF"] {
            assert!(!super::is_truthy(v), "{v}");
        }
        for v in ["1", "true", "yes"] {
            assert!(super::is_truthy(v), "{v}");
        }
    }

    /// The supervised child never sees `--unlock` values on its command line.
    #[test]
    fn child_args_drop_unlock() {
        let args = [
            "--json",
            "--unlock",
            "password:secret",
            "run",
            "--unlock=recovery:1",
            "--image",
            "x",
        ]
        .map(std::ffi::OsString::from);
        let out = super::without_unlock(args.into_iter());
        assert_eq!(
            out,
            ["--json", "run", "--image", "x"].map(std::ffi::OsString::from)
        );
    }
}
