//! One module per subcommand; each is a thin layer over the library crates.

pub mod ai;
pub mod audit;
pub mod contribute;
pub mod detect;
pub mod diagnose;
pub mod export;
pub mod extract;
pub mod fall;
pub mod findings;
pub mod image;
pub mod importer;
pub mod inspect;
pub mod list;
pub mod lists;
pub mod live;
pub mod mcp;
pub mod merge;
pub mod model_check;
pub mod node;
pub mod portable;
pub mod pr;
pub mod round;
pub mod run;
pub mod sample;
pub mod share;
pub mod synthesize;
pub mod truth;
pub mod validate;
pub mod verification;
pub mod verify;
pub mod version;
pub mod view;

use crate::out::{CliResult, input};
use crate::{Cli, Command};
use std::path::{Path, PathBuf};

/// `--unlock` of the commands that open images (storage devices, images, folders).
#[derive(clap::Args, Debug, Default)]
pub struct Unlock {
    /// Unlock encrypted volumes (BitLocker, LUKS), repeatable: `password:…`,
    /// `recovery:…` (48 digits), `bek:FILE` (startup key), `keyfile:FILE`, `key:HEX`
    /// (FVEK/master key); optionally for one volume only, e.g. `p2=password:…`. The values
    /// appear in no output, no report and no status file. Arguments are visible to other users
    /// of the machine in the process list: prefer `password:-` / `recovery:-` (one line read
    /// from stdin each; on a terminal a prompt without echo) or the environment variable
    /// `FLOWN6_UNLOCK` (one `[TARGET=]KIND:VALUE` per line).
    #[arg(long, value_name = "[TARGET=]KIND:VALUE")]
    pub unlock: Vec<String>,
}

impl Command {
    /// `--unlock` of the command, if it opens images at all.
    fn unlock(&self) -> Option<&[String]> {
        use image::Sub;
        let u = match self {
            Command::Run(a) => &a.unlock,
            Command::Detect(a) => &a.unlock,
            Command::Inspect(a) => &a.unlock,
            Command::List(a) => &a.unlock,
            Command::Sample(a) => &a.unlock,
            Command::Extract(a) => &a.unlock,
            Command::Enrich(a) => &a.unlock,
            Command::Portable(a) => &a.unlock,
            Command::View(a) => &a.unlock,
            Command::Node(a) => &a.unlock,
            Command::Synthesize(a) => &a.unlock,
            Command::Share(a) => &a.unlock,
            Command::Image(a) => match &a.command {
                Sub::Create(c) => &c.unlock,
                Sub::Browse(b) => &b.unlock,
                Sub::Scan(s) => &s.unlock,
                _ => return None,
            },
            _ => return None,
        };
        Some(&u.unlock)
    }
}

/// Keys from `--unlock` and `FLOWN6_UNLOCK` (set once per process).
static KEYS: std::sync::OnceLock<flown6_image::crypt::Keys> = std::sync::OnceLock::new();
/// The same keys as resolved specs (`-` already read from stdin), for a supervised child
/// process, which gets them via [`ENV_UNLOCK`], never via its command line.
static UNLOCK_SPECS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Environment variable with keys, one `[TARGET=]KIND:VALUE` per line (like `--unlock`).
pub const ENV_UNLOCK: &str = "FLOWN6_UNLOCK";

pub fn keys() -> flown6_image::crypt::Keys {
    KEYS.get().cloned().unwrap_or_default()
}

/// Resolved key specs of this process (see [`UNLOCK_SPECS`]).
pub(crate) fn unlock_specs() -> &'static [String] {
    UNLOCK_SPECS.get().map(Vec::as_slice).unwrap_or_default()
}

/// Kind of a `password:-` / `recovery:-` spec, whose value is read from stdin.
fn stdin_kind(spec: &str) -> Option<&str> {
    let rest = match spec.split_once('=') {
        Some((t, r)) if !t.contains(':') && !t.is_empty() => r,
        _ => spec,
    };
    let (kind, value) = rest.split_once(':')?;
    let k = kind.trim().to_ascii_lowercase();
    (value == "-"
        && matches!(
            k.as_str(),
            "password" | "passwort" | "pw" | "recovery" | "recovery-key" | "wiederherstellung"
        ))
    .then_some(kind)
}

/// Reads one line from stdin for a `KIND:-` spec. On a terminal a prompt goes to stderr and,
/// on Unix, echo is switched off while typing.
fn read_secret(spec: &str, kind: &str) -> std::io::Result<String> {
    use std::io::{BufRead, IsTerminal};
    let tty = std::io::stdin().is_terminal();
    #[cfg(unix)]
    let stty = |arg: &str| {
        tty && std::process::Command::new("stty")
            .arg(arg)
            .stdin(std::process::Stdio::inherit())
            .status()
            .is_ok_and(|s| s.success())
    };
    if tty {
        let target = spec.split_once('=').filter(|(t, _)| !t.contains(':'));
        match target {
            Some((t, _)) => eprint!("{kind} for {t}: "),
            None => eprint!("{kind}: "),
        }
    }
    #[cfg(unix)]
    let echo_off = stty("-echo");
    let mut line = String::new();
    let r = std::io::stdin().lock().read_line(&mut line);
    #[cfg(unix)]
    if echo_off {
        stty("echo");
    }
    if tty {
        eprintln!();
    }
    if r? == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "stdin ended before the key",
        ));
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// All key specs: `--unlock` arguments, then the lines of `FLOWN6_UNLOCK`; `password:-` and
/// `recovery:-` are replaced by one line of stdin each.
fn resolve_unlock(args: &[String]) -> Result<Vec<String>, crate::out::CliError> {
    let env = std::env::var(ENV_UNLOCK).unwrap_or_default();
    let mut out = vec![];
    for spec in args
        .iter()
        .map(String::as_str)
        .chain(env.lines().map(|l| l.trim_end_matches('\r')))
        .filter(|s| !s.trim().is_empty())
    {
        match stdin_kind(spec) {
            Some(kind) => {
                let v = read_secret(spec, kind).map_err(|e| {
                    flown6_log::report_any!(e);
                    input(anyhow::anyhow!("--unlock {kind}:-: {e}"))
                })?;
                out.push(format!("{}{v}", &spec[..spec.len() - 1]));
            }
            None => out.push(spec.to_string()),
        }
    }
    Ok(out)
}

pub fn dispatch(cli: Cli) -> CliResult {
    let json = cli.json;
    // Keys only for commands that open images, and only once per process (a pipeline step
    // dispatched in-process shares them): `FLOWN6_UNLOCK=password:-` must not make `version`
    // wait for stdin.
    let specs = match cli.command.unlock() {
        Some(own) if KEYS.get().is_none() => {
            let args: Vec<String> = cli.unlock.iter().chain(own).cloned().collect();
            resolve_unlock(&args)?
        }
        Some(_) => vec![],
        None => {
            if !cli.unlock.is_empty() {
                eprintln!("Note: --unlock has no effect on this command (it opens no image)");
            }
            vec![]
        }
    };
    if !specs.is_empty() {
        let k = flown6_image::crypt::Keys::parse_all(&specs).map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!("--unlock: {e}"))
        })?;
        let _ = KEYS.set(k);
        let _ = UNLOCK_SPECS.set(specs);
    }
    match cli.command {
        Command::Run(a) => run::run(a, json),
        Command::Validate(a) => validate::run(a, json),
        Command::Importer(a) => importer::run(a, json),
        Command::Detect(a) => detect::run(a, json),
        Command::Inspect(a) => inspect::run(a, json),
        Command::List(a) => list::run(a, json),
        Command::Lists(a) => lists::run(a, json),
        Command::Sample(a) => sample::run(a, json),
        Command::Extract(a) => extract::run(a, json),
        Command::Enrich(a) => ai::enrich(a, json),
        Command::Embed(a) => ai::embed(a, json),
        Command::Ai(a) => ai::run(a, json),
        Command::Export(a) => export::run(a, json),
        Command::Portable(a) => portable::run(a, json),
        Command::View(a) => view::run(a, json),
        Command::Node(a) => node::run(a, json),
        Command::Synthesize(a) => synthesize::run(a, json),
        Command::Findings(a) => findings::run(a, json),
        Command::Image(a) => image::run(a, json),
        Command::Live(a) => live::run(a, json),
        Command::Share(a) => share::run(a, json),
        Command::Verify(a) => verify::run(a, json),
        Command::Verification(a) => verification::run(a, json),
        Command::Truth(a) => truth::run(a, json),
        Command::Mcp(a) => mcp::run(a, json),
        Command::Merge(a) => merge::run(a, json),
        Command::Fall(a) => fall::run(a, json),
        Command::Contribute(a) => contribute::run(a, json),
        Command::ModelCheck(a) => model_check::run(a, json),
        Command::Pr(a) => pr::run(a, json),
        Command::Round(a) => round::run(a, json),
        Command::Version(a) => version::run(a, json),
        Command::Audit(a) => audit::run(a, json),
        Command::Diagnose(a) => diagnose::run(a, json),
    }
}

/// Name for activity logs: `name` if given, otherwise the system user (`USER`, `USERNAME`),
/// otherwise `fallback`. Empty values count as missing.
pub fn author_or(name: Option<String>, fallback: &str) -> String {
    name.into_iter()
        .chain(std::env::var("USER"))
        .chain(std::env::var("USERNAME"))
        .find(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// Catalog path from flag or `FLOWN6_CATALOG`.
pub fn catalog_path(flag: Option<PathBuf>) -> Result<PathBuf, crate::out::CliError> {
    flag.or_else(crate::env_catalog)
        .ok_or_else(|| input(anyhow::anyhow!("--catalog missing (or set FLOWN6_CATALOG)")))
}

pub fn load_catalog(root: &Path) -> Result<flown6_catalog::Catalog, crate::out::CliError> {
    let catalog = flown6_catalog::Catalog::load(root).map_err(|e| {
        flown6_log::report_any!(e);
        match e {
            flown6_catalog::CatalogError::Invalid { path, issues } => {
                let lines: Vec<String> = issues.iter().map(ToString::to_string).collect();
                input(anyhow::anyhow!(
                    "invalid description file {}:\n  {}",
                    path.display(),
                    lines.join("\n  ")
                ))
            }
            other => input(other),
        }
    })?;
    // ADR 0078: files for a newer FLOW are left out, not fatal; say so once.
    for s in &catalog.skipped {
        eprintln!("Note: skipped {} ({}): {}", s.id, s.file.display(), s.why);
    }
    Ok(catalog)
}

/// Adds the own importers (ADR 0089): every `*.yaml` in `importer/` next to the program, in the
/// configuration folder and in `FLOWN6_IMPORTERS`. A file that cannot be loaded is reported and
/// left out; the run goes on.
pub fn add_importers(catalog: &mut flown6_catalog::Catalog, config_dir: Option<PathBuf>) {
    let cfg = config_dir
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()));
    let dirs = flown6_catalog::importers::dirs(cfg.as_deref());
    if dirs.is_empty() {
        return;
    }
    let r = flown6_catalog::importers::add(catalog, &dirs);
    if !r.added.is_empty() {
        eprintln!(
            "Own importers: {}",
            r.added
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for (id, f) in r.duplicates {
        eprintln!(
            "Warning: own importer {} skipped, id {id} already loaded",
            f.display()
        );
    }
    for (f, e) in r.errors {
        eprintln!("Warning: own importer {} not loaded: {e}", f.display());
    }
}

/// Adds the local descriptions of FLOW Identify (ADR 0060): `verified` and `shared` ones,
/// `pending` ones only with `include_pending`. Report errors, do not abort; a description whose
/// file changed since it was registered is refused with a warning.
pub fn add_local_catalog(
    catalog: &mut flown6_catalog::Catalog,
    config_dir: Option<PathBuf>,
    include_pending: bool,
) {
    let Some(cfg) = config_dir
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()))
    else {
        return;
    };
    let local = match flown6_catalog::local::LocalCatalog::load(&cfg) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Note: local catalog not readable: {e}");
            return;
        }
    };
    let held: Vec<String> = local
        .entries
        .iter()
        .filter(|e| !flown6_catalog::local::status::loadable(&e.status, include_pending))
        .map(|e| format!("{} ({})", e.id, e.status))
        .collect();
    if !held.is_empty() {
        eprintln!(
            "Local descriptions not loaded (status; pending ones only with --local-pending): {}",
            held.join(", ")
        );
    }
    let local = local.active(include_pending);
    if local.entries.is_empty() {
        return;
    }
    let m = flown6_catalog::local::with_local(catalog, &local);
    if !m.added.is_empty() {
        eprintln!("Local descriptions: {}", m.added.join(", "));
    }
    if !m.superseded.is_empty() {
        eprintln!(
            "Local and in the catalog (official one applies): {}",
            m.superseded.join(", ")
        );
    }
    for (id, why) in m.refused {
        eprintln!("Warning: local description {id} refused: {why}");
    }
    for id in m.unchecked {
        eprintln!("Warning: local description {id} has no registered SHA-256; not checked");
    }
    for (root, e) in m.errors {
        eprintln!("Note: local description {} skipped: {e}", root.display());
    }
}

pub fn open_image(path: &Path) -> Result<Box<dyn flown6_image::ImageSource>, crate::out::CliError> {
    open_image_opts(path, None, false, None, &mut |_| {})
}

/// Like [`open_image`], optionally with carving in unallocated space (ADR 0028); `observe` also receives the
/// carving messages (status file of the run). `volumes_file`: overview of the volumes
/// as the generated file `$FLOW/volumes.json` (ADR 0057, for catalog runs). `cancel` aborts
/// opening (Ctrl+C).
pub fn open_image_opts(
    path: &Path,
    carve: Option<flown6_image::CarveOptions>,
    volumes_file: bool,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    observe: &mut dyn FnMut(&str),
) -> Result<Box<dyn flown6_image::ImageSource>, crate::out::CliError> {
    let opts = flown6_image::OpenOptions {
        keys: keys(),
        carve,
        cancel,
        volumes_file,
        // Runs (with volume overview) always yield a result, even without a file system.
        allow_empty: volumes_file,
        ..Default::default()
    };
    flown6_image::open_image_opts(path, &opts, &mut |m| {
        observe(m);
        crate::out::progress(m)
    })
    .map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!(
            "Image not readable: {e}{}",
            unlock_hint(&e)
        ))
    })
}

/// For an image that `--unlock` can decrypt (BitLocker, LUKS: their message carries
/// [`flown6_image::UNLOCK_HINT`]), how to give the key without it showing up in the process
/// list (`--unlock password:-` reads it from stdin).
fn unlock_hint(e: &flown6_image::ImageError) -> &'static str {
    const HINT: &str = " (give the key with `--unlock password:-`, `--unlock recovery:-`, `--unlock keyfile:FILE` or the environment variable FLOWN6_UNLOCK)";
    match e {
        flown6_image::ImageError::Encrypted(m) if m.contains(flown6_image::UNLOCK_HINT) => HINT,
        flown6_image::ImageError::KeyRejected(_) => HINT,
        _ => "",
    }
}

/// `path` made absolute with every existing part resolved (symlinks, `..`): the path itself if
/// it exists, otherwise its nearest existing ancestor plus the remaining components.
fn resolve_lenient(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut rest = vec![];
    let mut cur = abs.as_path();
    loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            return rest.iter().rev().fold(c, |p, n| p.join(n));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return abs,
        }
    }
}

/// Is `ext` (lower case) the extension of a further segment or companion of a split image:
/// `E01`…`EZZ`, `Ex01`, `L01`, `Lx01`, `s01` (split raw of the same format), `001`…, `aff4`.
fn segment_ext(ext: &str) -> bool {
    let b = ext.as_bytes();
    let alnum2 = |s: &[u8]| s.len() == 2 && s.iter().all(u8::is_ascii_alphanumeric);
    match b {
        [b'e' | b'l' | b's', rest @ ..] if alnum2(rest) => true,
        [b'e' | b'l', b'x', rest @ ..] if alnum2(rest) => true,
        [_, _, _] if b.iter().all(u8::is_ascii_digit) => true,
        _ => ext == "aff4",
    }
}

/// Same file system object (hard links included)?
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    let _ = (a, b);
    false
}

/// Why writing to `out` would change the evidence `image`, if it would: `out` is the image file
/// itself (also through a symlink or hard link), another segment or companion of it (`.E02`,
/// `.Ex01`, `.002`, `.aff4`, `-flat.vmdk`, the acquisition report `.acquire.*`) or lies inside a
/// directory image. Paths are compared resolved, so `./x`, `../d/x` and links do not slip through.
pub fn evidence_conflict(image: &Path, out: &Path) -> Option<String> {
    let img = std::fs::canonicalize(image).ok()?;
    let target = resolve_lenient(out);
    if img.is_dir() {
        return target.starts_with(&img).then(|| {
            format!(
                "{} is inside the image directory {}",
                out.display(),
                image.display()
            )
        });
    }
    if target == img || same_file(&img, &target) {
        return Some(format!(
            "{} is the image {}",
            out.display(),
            image.display()
        ));
    }
    if target.parent() != img.parent() {
        return None;
    }
    let lower = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().to_lowercase());
    let (Some(img_name), Some(img_stem), Some(name), Some(stem)) = (
        lower(img.file_name()),
        lower(img.file_stem()),
        lower(target.file_name()),
        lower(target.file_stem()),
    ) else {
        return None;
    };
    let ext = lower(target.extension()).unwrap_or_default();
    let img_ext = lower(img.extension()).unwrap_or_default();
    let companion = name == img_name
        || (stem == img_stem && segment_ext(&ext))
        // VMDK and friends: `disk-flat.vmdk`, `disk-s001.vmdk`.
        || (!ext.is_empty() && ext == img_ext && stem.starts_with(&format!("{img_stem}-")))
        // Acquisition report and its siblings (`A1.acquire.json`, `disk.img.acquire.txt`).
        || name.starts_with(&format!("{img_stem}.acquire."))
        || name.starts_with(&format!("{img_name}.acquire."));
    companion.then(|| {
        format!(
            "{} is a segment or companion file of the image {}",
            out.display(),
            image.display()
        )
    })
}

/// Refuses an output path that would change the evidence (see [`evidence_conflict`]); exit 1,
/// regardless of `--overwrite`. `flag` names the option in the message (`--out`).
pub fn check_not_evidence(image: &Path, out: &Path, flag: &str) -> crate::out::CliResult {
    match evidence_conflict(image, out) {
        Some(why) => Err(input(anyhow::anyhow!(
            "{flag}: {why}; the evidence is never written to. Choose a target outside the image."
        ))),
        None => Ok(()),
    }
}

/// Size like `50M`, `100M`, `2G`, `512K` or bytes.
pub fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let (num, mult) = match t.chars().last() {
        Some('K' | 'k') => (&t[..t.len() - 1], 1u64 << 10),
        Some('M' | 'm') => (&t[..t.len() - 1], 1 << 20),
        Some('G' | 'g') => (&t[..t.len() - 1], 1 << 30),
        _ => (t, 1),
    };
    num.trim()
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .ok_or_else(|| format!("invalid size `{s}` (e.g. 50M)"))
}

/// Like [`parse_size`]; `all` (or `alle`) means no limit (`None`).
pub fn parse_size_or_all(s: &str) -> Result<Option<u64>, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "all" | "alle" => Ok(None),
        _ => parse_size(s).map(Some),
    }
}

/// Annotations of a case with exhibits are read or written next: takes over a new case index that
/// still waits beside the previous one; exit 1 if FLOW Explore shows the previous one.
pub fn settle_annotations(f: &flown6_case::fall::Fall) -> CliResult {
    if f.settle_annotations() {
        return Ok(());
    }
    Err(input(anyhow::anyhow!(
        "The new case index of {} is not taken over yet, so the annotations do not match it. Load it in FLOW Explore (or close the case there) and try again.",
        f.dir.display()
    )))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::parse_size;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("512"), Ok(512));
        assert_eq!(parse_size("50M"), Ok(50 << 20));
        assert_eq!(parse_size(" 2g "), Ok(2 << 30));
        assert_eq!(parse_size("4 K"), Ok(4096));
        assert!(parse_size("M").is_err());
        assert!(parse_size("-1").is_err());
        assert!(parse_size("1.5G").is_err());
        // Overflow is invalid input, not a panic and not a silent wrap-around.
        assert!(parse_size("99999999999999G").is_err());
        assert_eq!(super::parse_size_or_all("all"), Ok(None));
        assert_eq!(super::parse_size_or_all("2G"), Ok(Some(2 << 30)));
        assert!(super::parse_size_or_all("lots").is_err());
    }

    /// Outputs that would write into the evidence are recognised, whatever their spelling.
    #[test]
    fn evidence_targets() {
        use super::evidence_conflict as c;
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        std::fs::write(p.join("m.E01"), b"x").unwrap();
        std::fs::write(p.join("ev.img"), b"x").unwrap();
        std::fs::create_dir_all(p.join("evd/sub")).unwrap();
        let img = p.join("m.E01");
        assert!(c(&img, &img).is_some());
        assert!(c(&img, &p.join("evd/../m.E01")).is_some());
        assert!(c(&img, &p.join("m.E02")).is_some());
        assert!(c(&img, &p.join("m.Ex01")).is_some());
        assert!(c(&img, &p.join("m.acquire.json")).is_some());
        assert!(c(&img, &p.join("m.db")).is_none());
        assert!(c(&img, &p.join("case.db")).is_none());
        let raw = p.join("ev.img");
        assert!(c(&raw, &p.join("ev.002")).is_some());
        assert!(c(&raw, &p.join("ev.img.acquire.txt")).is_some());
        assert!(c(&raw, &p.join("out/ev.img")).is_none());
        let dir = p.join("evd");
        assert!(c(&dir, &p.join("evd/sub/x.db")).is_some());
        assert!(c(&dir, &p.join("evd/new/deeper/media")).is_some());
        assert!(c(&dir, &p.join("evd2/x.db")).is_none());
        assert!(c(&p.join("missing.img"), &p.join("missing.img")).is_none());
        #[cfg(unix)]
        {
            std::fs::hard_link(&raw, p.join("link.db")).unwrap();
            assert!(c(&raw, &p.join("link.db")).is_some());
            std::os::unix::fs::symlink(&raw, p.join("sym.db")).unwrap();
            assert!(c(&raw, &p.join("sym.db")).is_some());
        }
    }
}
