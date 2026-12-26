//! `flowN6 image`: list storage devices, create disk images (E01, AFF4, raw) and verify them.
//! Thin layer over `flown6-acquire`; the app's "Create disk image" uses the same functions.

use crate::out::{self, CliResult, abort, human, input, internal, validation};
use flown6_acquire::{Compression, Event, Format, HashSet, Options, Repair};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Sub,
}

#[derive(clap::Subcommand)]
pub enum Sub {
    /// List the storage devices of this computer (model, serial number, size, write protection).
    Devices,
    /// Create an image: storage device, partition, file or existing image (conversion).
    /// With `--select` a logical acquisition of selected files and folders (AFF4-L).
    Create(Box<CreateArgs>),
    /// List the files of a volume, image or folder (for `create --select`).
    Browse(BrowseArgs),
    /// Verify an image: re-hash its content and compare with the acquisition report or given hashes.
    Verify(VerifyArgs),
    /// Detect encrypted volumes (BitLocker, LUKS, CoreStorage) of a source or an image;
    /// with `--unlock` checks whether the key fits.
    Scan(ScanArgs),
    /// Software write block for newly attached storage devices: `status`, `on`, `off`
    /// (Windows: USB WriteProtect + automount off; Linux: volatile udev rule).
    /// Needs administrator or root rights. Default: off.
    Writeblock(WriteblockArgs),
}

#[derive(clap::Args)]
pub struct WriteblockArgs {
    /// `status` (default), `on` or `off`.
    #[arg(default_value = "status", value_parser = ["status", "on", "off"])]
    pub action: String,
}

#[derive(clap::Args)]
pub struct BrowseArgs {
    /// Volume (`/dev/sdb1`, `\\.\C:`), image or folder.
    pub source: PathBuf,
    /// Folder in the volume (`Users/x`); empty = root.
    #[arg(default_value = "")]
    pub dir: String,
    /// Mount point of the volume: fallback when it cannot be read raw.
    #[arg(long)]
    pub mount: Option<PathBuf>,
    /// `raw` (read the file system itself, including locked files) or `host` (through the
    /// operating system from `--mount`).
    #[arg(long, value_parser = ["raw", "host"])]
    pub read_mode: Option<String>,
    /// Read existing shadow copies and show their versions (can take minutes).
    #[arg(long)]
    pub snapshots: bool,
    /// `<folder>` is a file: show all its versions (today, shadow copies, deleted).
    #[arg(long)]
    pub versions: bool,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

#[derive(clap::Args)]
pub struct ScanArgs {
    /// Storage device, partition, file or image.
    pub source: PathBuf,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

#[derive(clap::Args)]
pub struct CreateArgs {
    /// Source: `/dev/sdb`, `\\.\PhysicalDrive1`, partition, file or image (E01, AFF4, VMDK, …).
    pub source: PathBuf,
    /// Target with or without extension, e.g. `/cases/2026-0815/A1` → `A1.E01`, `A1.aff4`, `A1.raw`.
    #[arg(short, long)]
    pub out: PathBuf,
    /// Format: `e01` (default), `aff4`, `raw`; with `--select` `aff4l` (default, AFF4-L) or
    /// `zip` (uncompressed, hash list `$FLOW/files.csv` inside).
    #[arg(long)]
    pub format: Option<String>,
    /// Logical acquisition (ADR 0061): only these files or folders of the source (path relative
    /// to the volume root, repeatable; `/` = everything) into an AFF4-L container.
    #[arg(long, value_name = "PATH")]
    pub select: Vec<String>,
    /// Logical acquisition: mount point of the volume (fallback when it cannot be read raw).
    #[arg(long)]
    pub mount: Option<PathBuf>,
    /// Logical acquisition: force `raw` or `host` (see `image browse`).
    #[arg(long, value_parser = ["raw", "host"])]
    pub read_mode: Option<String>,
    /// Windows: read a mounted volume from a shadow copy (VSS) – a consistent state despite
    /// the running system. Needs administrator rights.
    #[arg(long)]
    pub snapshot: bool,
    /// Logical acquisition: only the current state. Without this flag, selected folders and files
    /// bring all their versions (deleted, existing shadow copies, earlier states; ADR 0064);
    /// individually selected versions (`[deleted]/…`) always come along.
    #[arg(long)]
    pub only_current: bool,
    /// Compression. E01: none, fast, best. AFF4: none, snappy, lz4, deflate. Default: fast or snappy.
    #[arg(long, value_parser = parse_compression)]
    pub compression: Option<Compression>,
    /// Hashes in addition to SHA-256: `md5,sha1` (default), `md5`, `sha1` or `none`.
    #[arg(long, default_value = "md5,sha1", value_parser = parse_hashes)]
    pub hash: HashSet,
    /// Segment size, e.g. `1500M`, `4G`, `64G`; `none` (or `0`) = no segmentation
    /// (E01 default 1500M; raw default a single file).
    #[arg(long, value_parser = parse_segment)]
    pub segment_size: Option<u64>,
    /// Repair on read errors: `auto` (default: sector by sector, rescue on heavy damage),
    /// `off`, `sector`, `rescue`, `intensive`.
    #[arg(long, default_value = "auto", value_parser = parse_repair)]
    pub repair: Repair,
    /// Retries per unreadable sector (default 3, intensive 8).
    #[arg(long)]
    pub retries: Option<u32>,
    /// Give up on a storage device that has delivered nothing for this many seconds (and at least
    /// 1000 attempts in a row); the rest counts as unreadable, the map stays resumable.
    /// Default 3600 (1 h).
    #[arg(long, value_name = "SECONDS", env = "FLOWN6_GIVE_UP_SECS")]
    pub give_up: Option<u64>,
    /// How long (seconds) to wait for a vanished storage device (USB reset) before the
    /// acquisition stops in a resumable state. Default 60.
    #[arg(long, value_name = "SECONDS", env = "FLOWN6_DEVICE_WAIT_SECS")]
    pub device_wait: Option<u64>,
    /// Do not verify after the acquisition.
    #[arg(long)]
    pub no_verify: bool,
    /// Read the source again after the acquisition and compare.
    #[arg(long)]
    pub verify_source: bool,
    /// Resume a cancelled rescue or interrupted acquisition (map file or
    /// `<target>.resume.json` next to the target, e.g. after "target full").
    #[arg(long)]
    pub resume: bool,
    /// Keep the intermediate raw image of a rescue.
    #[arg(long)]
    pub keep_rescue_image: bool,
    /// Exit code 2 if sectors stayed unreadable.
    #[arg(long)]
    pub strict: bool,
    /// Software write block: have the operating system write-protect the source device during the
    /// acquisition (Linux `BLKROSET`, Windows read-only attribute) and lift it afterwards. Needs
    /// root or administrator rights; if it fails, the acquisition does not start.
    #[arg(long)]
    pub write_block: bool,
    /// For encrypted volumes (keys via `--unlock`): `none` (default, only as on the device),
    /// `only` (decrypted only), `both` (both; the decrypted image is named `<target>-decrypted`).
    /// The whole device is decrypted with the same partition table, the unlocked volumes in
    /// plaintext.
    #[arg(long, default_value = "none", value_parser = parse_decrypt)]
    pub decrypt: flown6_acquire::Decrypt,
    /// Case number, stored in the image (E01 header, AFF4) and the acquisition report.
    #[arg(long, default_value = "")]
    pub case_number: String,
    /// Evidence number of the exhibit, stored in the image and the report.
    #[arg(long, default_value = "")]
    pub evidence_number: String,
    /// Examiner's name, stored in the image and the report.
    #[arg(long, default_value = "", env = "FLOWN6_EXAMINER")]
    pub examiner: String,
    /// Description of the exhibit, stored in the image and the report.
    #[arg(long, default_value = "")]
    pub description: String,
    /// Notes, stored in the image and the report.
    #[arg(long, default_value = "")]
    pub notes: String,
    /// Pipeline: then Processing (like `flowN6 run`) with case file `<FOLDER>/case.db`; it must
    /// not exist yet.
    #[arg(long, value_name = "FOLDER")]
    pub then_run: Option<PathBuf>,
    /// Catalog for `--then-run` and `--then-agent` (default from FLOWN6_CATALOG).
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Platforms for `--then-run` (repeatable), otherwise all.
    #[arg(long)]
    pub platform: Vec<String>,
    /// Pipeline: then FLOW Identify (like `flowN6 contribute`) on the new image – finds data
    /// sources the catalog does not read yet (completeness check).
    #[arg(long)]
    pub then_agent: bool,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

#[derive(clap::Args)]
pub struct VerifyArgs {
    /// First image file (`.E01`, `.aff4`, `.raw`, `.001`).
    pub image: PathBuf,
    /// Acquisition report (`<image>.acquire.json`); default: next to the image, if present.
    #[arg(long)]
    pub report: Option<PathBuf>,
    /// Expected MD5 (32 hex digits), e.g. from the label of the exhibit.
    #[arg(long, value_parser = hex_hash::<32>)]
    pub md5: Option<String>,
    /// Expected SHA-1 (40 hex digits).
    #[arg(long, value_parser = hex_hash::<40>)]
    pub sha1: Option<String>,
    /// Expected SHA-256 (64 hex digits).
    #[arg(long, value_parser = hex_hash::<64>)]
    pub sha256: Option<String>,
}

/// An expected hash of `N` hex digits (lower case); anything else is an input error, not a
/// mismatch.
fn hex_hash<const N: usize>(s: &str) -> Result<String, String> {
    let t = s.trim();
    if t.len() == N && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(t.to_ascii_lowercase())
    } else {
        Err(format!("expected {N} hex digits, got `{s}`"))
    }
}

/// Options of `image create` that have no effect in the chosen kind of acquisition: accepting
/// them silently would suggest e.g. a write block that was never set. Values from environment
/// variables (`FLOWN6_GIVE_UP_SECS`, `FLOWN6_DEVICE_WAIT_SECS`) apply generally and do not count.
fn ineffective_options(a: &CreateArgs) -> Vec<&'static str> {
    let env = |v: Option<u64>, name: &str| {
        v.is_some() && std::env::var(name).ok().and_then(|s| s.trim().parse().ok()) != v
    };
    let list: Vec<(&'static str, bool)> = if a.select.is_empty() {
        vec![
            ("--mount", a.mount.is_some()),
            ("--read-mode", a.read_mode.is_some()),
            ("--only-current", a.only_current),
        ]
    } else {
        vec![
            (
                "--compression",
                a.compression.is_some_and(|c| c != Compression::None),
            ),
            ("--segment-size", a.segment_size.is_some_and(|s| s > 0)),
            ("--repair", a.repair != Repair::Auto),
            ("--retries", a.retries.is_some()),
            ("--give-up", env(a.give_up, "FLOWN6_GIVE_UP_SECS")),
            (
                "--device-wait",
                env(a.device_wait, "FLOWN6_DEVICE_WAIT_SECS"),
            ),
            ("--verify-source", a.verify_source),
            ("--resume", a.resume),
            ("--keep-rescue-image", a.keep_rescue_image),
            ("--write-block", a.write_block),
            ("--decrypt", a.decrypt != flown6_acquire::Decrypt::None),
        ]
    };
    list.into_iter().filter(|o| o.1).map(|o| o.0).collect()
}

fn parse_format(s: &str) -> Result<Format, String> {
    Format::parse(s).ok_or_else(|| format!("unknown format `{s}` (e01, aff4, raw)"))
}

fn parse_decrypt(s: &str) -> Result<flown6_acquire::Decrypt, String> {
    flown6_acquire::Decrypt::parse(s).ok_or_else(|| format!("`{s}`: none, only or both"))
}

fn parse_compression(s: &str) -> Result<Compression, String> {
    Compression::parse(s).ok_or_else(|| format!("unknown compression `{s}`"))
}

/// Segment size; `none`/`ohne`/`0` means no segmentation (`0`).
fn parse_segment(s: &str) -> Result<u64, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "none" | "ohne" => Ok(0),
        _ => super::parse_size(s),
    }
}

fn parse_repair(s: &str) -> Result<Repair, String> {
    Repair::parse(s)
        .ok_or_else(|| format!("unknown repair mode `{s}` (auto, off, sector, rescue, intensive)"))
}

fn parse_hashes(s: &str) -> Result<HashSet, String> {
    let mut h = HashSet {
        md5: false,
        sha1: false,
    };
    for p in s.split(',').map(|p| p.trim().to_ascii_lowercase()) {
        match p.as_str() {
            "md5" => h.md5 = true,
            "sha1" | "sha-1" => h.sha1 = true,
            "sha256" | "sha-256" | "none" | "" => {}
            _ => return Err(format!("unknown hash `{p}` (md5, sha1, sha256)")),
        }
    }
    Ok(h)
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.command {
        Sub::Devices => devices(json),
        Sub::Create(c) => create(*c, json),
        Sub::Browse(b) => browse(b, json),
        Sub::Verify(v) => verify(v, json),
        Sub::Scan(s) => scan(s, json),
        Sub::Writeblock(w) => writeblock(w, json),
    }
}

fn writeblock(a: WriteblockArgs, json: bool) -> CliResult {
    use flown6_acquire::writeblock;
    let st = match a.action.as_str() {
        "on" => writeblock::set_policy(true).map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!("{e}"))
        })?,
        "off" => writeblock::set_policy(false).map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!("{e}"))
        })?,
        _ => writeblock::policy_status(),
    };
    if json {
        return out::json("writeblock", &st);
    }
    if !st.supported {
        println!("Software write block is not implemented on this operating system.");
        return Ok(());
    }
    println!(
        "Write block for newly attached storage devices: {}",
        if st.active { "ON" } else { "off" }
    );
    if let Some(m) = st.automount {
        println!("Automount: {}", if m { "on" } else { "off" });
    }
    println!("Method: {}", st.method);
    if !st.can_change {
        println!("Changing it needs administrator or root rights.");
    }
    for n in &st.notes {
        println!("Note: {n}");
    }
    Ok(())
}

fn devices(json: bool) -> CliResult {
    let st = flown6_acquire::list_storage();
    if json {
        for d in &st.devices {
            out::jsonl(d)?;
        }
        for g in &st.groups {
            out::jsonl(&serde_json::json!({ "group": true, "device": g }))?;
        }
        for h in &st.hints {
            out::progress(&format!("Note: {h}"));
        }
        return Ok(());
    }
    if st.devices.is_empty() && st.groups.is_empty() {
        println!("No storage devices found.");
    }
    for d in &st.devices {
        let i = &d.info;
        let mut flags = Vec::new();
        if let Some(b) = &i.bus {
            flags.push(b.clone());
        }
        if i.removable {
            flags.push("removable".into());
        }
        if i.read_only == Some(true) {
            flags.push("write-protected".into());
        }
        if d.system {
            flags.push("System".into());
        }
        if !d.readable {
            flags.push("not readable".into());
        }
        println!(
            "{:<22} {:>10}  {}{}  [{}]",
            i.path,
            human(i.size),
            [i.vendor.as_deref(), i.model.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" "),
            i.serial
                .as_deref()
                .map(|s| format!("  S/N {s}"))
                .unwrap_or_default(),
            flags.join(", ")
        );
        for c in &i.children {
            print_volume(c, 1);
        }
        for p in &d.partitions {
            print_volume(p, 1);
        }
        if let Some(n) = &d.note {
            println!("  {n}");
        }
    }
    if !st.groups.is_empty() {
        println!("\nVolumes spanning several devices:");
        for g in &st.groups {
            print_volume(&g.info, 0);
            println!("  consists of: {}", g.info.members.join(", "));
            if let Some(n) = &g.note {
                println!("  {n}");
            }
        }
    }
    for h in &st.hints {
        eprintln!("Note: {h}");
    }
    Ok(())
}

/// One line per volume, indented by level, with the volumes on top of it below.
fn print_volume(v: &flown6_acquire::SourceInfo, depth: usize) {
    let mut desc = Vec::new();
    if let Some(m) = &v.model {
        desc.push(m.clone());
    }
    if let Some(f) = &v.filesystem {
        desc.push(f.clone());
    }
    if let Some(l) = &v.label {
        desc.push(format!("“{l}”"));
    }
    if !v.mounts.is_empty() {
        desc.push(format!("→ {}", v.mounts.join(", ")));
    }
    let pad = "  ".repeat(depth);
    let w = 22usize.saturating_sub(depth * 2);
    println!(
        "{pad}{:<w$} {:>10}  {}",
        v.path,
        human(v.size),
        desc.join("  ")
    );
    for c in &v.children {
        print_volume(c, depth + 1);
    }
}

fn browse(a: BrowseArgs, json: bool) -> CliResult {
    use flown6_acquire::browse::{Browser, Mode};
    let mode = a.read_mode.as_deref().and_then(Mode::parse);
    let b = Browser::open(&a.source, a.mount.as_deref(), mode, &super::keys()).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!("{}: {e}", a.source.display()))
    })?;
    if (a.snapshots || a.versions) && !b.snapshots().is_empty() {
        eprintln!("Reading {} shadow copies …", b.snapshots().len());
        b.load_snapshots();
        let st = b.snapshot_status();
        eprintln!("{} versions from shadow copies", st.versions);
        for e in &st.errors {
            eprintln!("Note: {e}");
        }
    } else if !b.snapshots().is_empty() {
        eprintln!(
            "Note: {} shadow copies – their versions with --snapshots",
            b.snapshots().len()
        );
    }
    if a.versions {
        let v = b.versions(&a.dir);
        if v.is_empty() {
            return Err(input(anyhow::anyhow!("{}: not a file", a.dir)));
        }
        for x in &v {
            if json {
                out::jsonl(x)?;
                continue;
            }
            let when = match (x.snapshot, x.created) {
                (Some(n), Some(t)) => {
                    format!("shadow copy {n} ({})", flown6_acquire::util::iso(t))
                }
                (Some(n), None) => format!("shadow copy {n}"),
                _ => version_label(x.state).to_string(),
            };
            println!(
                "{:<34} {:>10}  {:<20}  {:<14} {}",
                when,
                human(x.size),
                x.mtime.map(flown6_acquire::util::iso).unwrap_or_default(),
                compare_label(x.compare),
                x.path
            );
        }
        return Ok(());
    }
    let nodes = b.list(&a.dir).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!("{}: {e}", a.dir))
    })?;
    if json {
        for n in &nodes {
            out::jsonl(n)?;
        }
        return Ok(());
    }
    eprintln!(
        "{} – {} ({})",
        a.source.display(),
        b.kind,
        match b.mode {
            Mode::Raw => "read raw",
            Mode::Host => "through the operating system",
        }
    );
    for w in &b.warnings {
        eprintln!("Note: {w}");
    }
    for n in &nodes {
        let extra = match (n.dir, n.files) {
            (true, Some(f)) if n.deleted => format!("{f} files, none today"),
            (true, Some(f)) => format!("{f} files"),
            (true, None) => String::new(),
            (false, _) => {
                let mut x = Vec::new();
                if let Some(st) = n.state {
                    x.push(version_label(st).to_string());
                }
                if let Some(v) = n.versions {
                    x.push(match n.differs {
                        Some(d) => format!("+{v} versions, {d} differ"),
                        None => format!("+{v} versions"),
                    });
                }
                x.join(", ")
            }
        };
        println!(
            "{:<1} {:>10}  {}{}  {extra}",
            if n.dir { "d" } else { "-" },
            if n.dir && n.files.is_none() {
                String::new()
            } else {
                human(n.size)
            },
            n.name,
            if n.dir { "/" } else { "" }
        );
    }
    Ok(())
}

fn version_label(state: &str) -> &'static str {
    match state {
        "current" => "today",
        "snapshot" => "shadow copy",
        "earlier" => "earlier state",
        "deleted" => "deleted",
        "name-only" => "deleted, name only",
        "carved" => "carved",
        _ => "?",
    }
}

fn compare_label(c: &str) -> &'static str {
    match c {
        "same" => "same",
        "differs" => "differs",
        "no-current" => "missing today",
        _ => "",
    }
}

fn create(a: CreateArgs, json: bool) -> CliResult {
    let bad = ineffective_options(&a);
    if !bad.is_empty() {
        let list = bad.join(", ");
        return Err(input(if a.select.is_empty() {
            anyhow::anyhow!("{list}: only for a logical acquisition (with --select)")
        } else {
            anyhow::anyhow!("{list}: not possible for a logical acquisition (--select)")
        }));
    }
    // Like `flowN6 run`: an existing case file is not replaced – reported here before the
    // acquisition, not hours later at the pipeline step.
    if let Some(dir) = &a.then_run {
        let case = dir.join("case.db");
        super::check_not_evidence(&a.source, &case, "--then-run")?;
        if std::fs::symlink_metadata(&case).is_ok() {
            return Err(input(anyhow::anyhow!(
                "The case file {} already exists; --then-run needs a folder without case.db.",
                case.display()
            )));
        }
    }
    let logical = !a.select.is_empty();
    let mut container = flown6_acquire::logical::Container::Aff4l;
    let format = match (a.format.as_deref(), logical) {
        (None, _) => Format::E01,
        (Some(f), true) => {
            container = flown6_acquire::logical::Container::parse(f).ok_or_else(|| {
                input(anyhow::anyhow!(
                    "A logical acquisition (--select) is written as AFF4-L (`aff4l`) or `zip`, not as `{f}`"
                ))
            })?;
            Format::Aff4
        }
        (Some(f), false) => parse_format(f).map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!(e))
        })?,
    };
    let mut o = Options::new(a.source.clone(), a.out.clone(), format);
    o.snapshot = a.snapshot;
    if let Some(c) = a.compression {
        o.compression = c;
    }
    o.hashes = a.hash;
    o.segment_size = a.segment_size;
    o.repair = a.repair;
    o.retries = a.retries;
    o.give_up_secs = a.give_up;
    o.device_wait_secs = a.device_wait;
    o.verify = !a.no_verify;
    o.verify_source = a.verify_source;
    o.resume = a.resume;
    o.keep_rescue_image = a.keep_rescue_image;
    o.write_block = a.write_block;
    o.decrypt = a.decrypt;
    o.keys = super::keys();
    o.metadata = flown6_acquire::Metadata {
        case_number: a.case_number,
        evidence_number: a.evidence_number,
        examiner: a.examiner,
        description: a.description,
        notes: a.notes,
    };
    // Status file for FLOW (ADR 0014).
    let tracker = flown6_view::runs::Tracker::start(
        flown6_view::launcher::config_dir(&Default::default()).as_deref(),
        "image",
        &a.source.display().to_string(),
        Some(&a.out.display().to_string()),
    );
    let cancel = crate::cancel::begin();
    let mut p = out::Progress::new(json);
    let mut on = |e: Event| {
        if let Event::Progress {
            phase, done, total, ..
        } = &e
        {
            let pct = (*total > 0).then(|| *done as f64 * 100.0 / *total as f64);
            tracker.progress(phase, pct, None);
        }
        p.event(&e);
    };
    let result = if logical {
        use flown6_acquire::browse::{Browser, Mode};
        use flown6_acquire::logical::{LogicalOptions, Part, acquire_logical};
        let paths = a
            .select
            .iter()
            .map(|s| s.trim_matches('/').to_string())
            .collect();
        let mut lo = LogicalOptions::new(
            vec![Part {
                source: a.source.clone(),
                mount: a.mount.clone(),
                paths,
                mode: a.read_mode.as_deref().and_then(Mode::parse),
            }],
            a.out.clone(),
        );
        lo.container = container;
        lo.hashes = o.hashes;
        lo.verify = o.verify;
        lo.metadata = o.metadata.clone();
        lo.snapshot = a.snapshot;
        lo.keys = o.keys.clone();
        lo.versions = !a.only_current;
        let keys = o.keys.clone();
        acquire_logical(
            &lo,
            &mut |part| {
                Browser::open(&part.source, part.mount.as_deref(), part.mode, &keys)
                    .map(std::sync::Arc::new)
            },
            &mut on,
            &cancel,
        )
    } else {
        flown6_acquire::acquire(&o, &mut on, &cancel)
    };
    p.finish();
    let mut report = match result {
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
    let bad = report.repair.bad_sectors;
    // Bytes a damaged source image only delivered as zeros: like unreadable sectors for
    // `--strict`.
    let damaged = report.repair.damaged_bytes;
    let verify_cancelled = report.state == "done" && report.verification.cancelled;
    // The result exists only in this output when its report could not be written.
    let report_missing = report.report_file.is_none();
    match report.state.as_str() {
        "done" if report_missing => tracker.finish(
            "failed",
            None,
            Some(out::EXIT_INPUT),
            Some("the acquisition report could not be written".into()),
        ),
        "done" if verify_cancelled => tracker.finish(
            "cancelled",
            None,
            Some(out::EXIT_UNVERIFIED),
            Some("verification cancelled – image complete but not verified".into()),
        ),
        "done" => tracker.finish("done", None, Some(0), None),
        "cancelled" => tracker.finish(
            "cancelled",
            None,
            Some(out::EXIT_ABORT),
            report.error.clone(),
        ),
        _ => tracker.finish("failed", None, Some(out::EXIT_INPUT), report.error.clone()),
    }
    // The acquisition is over: from here on Ctrl+C applies to the pipeline step (`run` registers
    // itself again; in interactive `contribute` it exits immediately).
    drop(cancel);
    // Pipeline: preferably on the decrypted image (needs no keys any more).
    let mut pipeline_error = None;
    // `--then-run --json`: the run's JSON object, nested into the one output object; likewise
    // that of `--then-agent`.
    let mut run_json: Option<serde_json::Value> = None;
    let mut identify_json: Option<serde_json::Value> = None;
    // No pipeline after a cancelled verification: the user asked to stop.
    if report.state == "done" && !verify_cancelled {
        let image = report
            .related
            .iter()
            .find(|r| r.role == "decrypted" && r.state == "done")
            .and_then(|r| r.files.first().map(PathBuf::from))
            .or_else(|| report.image())
            .unwrap_or_default();
        if let Some(dir) = &a.then_run {
            let case = dir.join("case.db");
            out::progress(&format!("== Pipeline: Processing → {}", case.display()));
            let mut argv = vec![
                "flowN6".to_string(),
                "run".into(),
                "--image".into(),
                image.display().to_string(),
                "--out".into(),
                case.display().to_string(),
            ];
            if let Some(c) = &a.catalog {
                argv.push("--catalog".into());
                argv.push(c.display().to_string());
            }
            for pl in &a.platform {
                argv.push("--platform".into());
                argv.push(pl.clone());
            }
            if json {
                argv.insert(1, "--json".into());
            }
            // Keys of this invocation reach the supervised child via `FLOWN6_UNLOCK` (see
            // `run::supervise_args_to`), never on its command line; in-process runs share them.
            std::fs::create_dir_all(dir).map_err(input)?;
            // Like `flowN6 run`, as a supervised child process (ADR 0065): a crash on broken
            // data aborts neither the imaging result nor the run.
            let r = if super::run::can_supervise() {
                let args: Vec<std::ffi::OsString> =
                    argv.iter().skip(1).map(std::ffi::OsString::from).collect();
                // With `--json` the child's stdout is collected, not passed through: stdout gets
                // exactly one JSON object (see below).
                let captured = json.then(|| dir.join(".flown6-run-stdout.tmp"));
                let r = super::run::supervise_args_to(&args, &case, captured.as_deref());
                if let Some(c) = &captured {
                    run_json = std::fs::read_to_string(c)
                        .ok()
                        .and_then(|t| out::last_json_object(&t));
                    let _ = std::fs::remove_file(c);
                }
                match r {
                    Ok(0) => Ok(()),
                    Ok(code) => Err(crate::out::CliError {
                        code,
                        error: anyhow::anyhow!("Processing ended with exit code {code}"),
                    }),
                    Err(e) => Err(e),
                }
            } else {
                let cli = <crate::Cli as clap::Parser>::try_parse_from(&argv).map_err(internal)?;
                if json {
                    let (r, lines) = out::capture(|| super::dispatch(cli));
                    run_json = out::last_json_object(&lines.join("\n"));
                    r
                } else {
                    super::dispatch(cli)
                }
            };
            report.pipeline.push(match &r {
                Ok(()) => format!("Processing: {}", case.display()),
                Err(e) => format!("Processing failed: {}", e.error),
            });
            pipeline_error = r.err();
        }
        if a.then_agent && pipeline_error.is_none() {
            out::progress("== Pipeline: FLOW Identify (completeness check)");
            let mut argv = vec![
                "flowN6".to_string(),
                "contribute".into(),
                "--image".into(),
                image.display().to_string(),
            ];
            if let Some(c) = &a.catalog {
                argv.push("--catalog".into());
                argv.push(c.display().to_string());
            }
            if json {
                argv.insert(1, "--json".into());
            }
            let cli = <crate::Cli as clap::Parser>::try_parse_from(&argv).map_err(internal)?;
            let r = if json {
                let (r, lines) = out::capture(|| super::dispatch(cli));
                identify_json = out::last_json_object(&lines.join("\n"));
                r
            } else {
                super::dispatch(cli)
            };
            report.pipeline.push(match &r {
                Ok(()) => "FLOW Identify: completed".to_string(),
                Err(e) => format!("FLOW Identify: {}", e.error),
            });
            pipeline_error = r.err();
        }
        if !report.pipeline.is_empty()
            && let Some(f) = report.report_file.clone()
        {
            let base = f.trim_end_matches(".acquire.json").to_string();
            let _ = report.save(std::path::Path::new(&base));
        }
    }
    // With `--json` exactly one object on stdout, also if a pipeline step failed; with
    // `--then-run` the acquisition report and the run's object side by side.
    if json {
        if a.then_run.is_some() {
            let image = serde_json::to_value(&report).map_err(internal)?;
            let mut v = serde_json::json!({ "image": image, "run": run_json });
            if let Some(i) = identify_json {
                v["identify"] = i;
            }
            out::json("image-run", &v)?;
        } else {
            let mut v = serde_json::to_value(&report).map_err(internal)?;
            if let Some(i) = identify_json {
                v["identify"] = i;
            }
            out::json("image", &v)?;
        }
    }
    // Only after saving: the report also names a failed pipeline step.
    if let Some(e) = pipeline_error {
        return Err(e);
    }
    if !json {
        println!(
            "State: {}",
            match report.state.as_str() {
                "done" if verify_cancelled => "completed, verification cancelled",
                "done" => "completed",
                "cancelled" => "cancelled",
                _ => "failed",
            }
        );
        if let Some(e) = &report.error {
            println!("Error: {e}");
        }
        for f in &report.target.files {
            println!("Image: {f}");
        }
        if let Some(h) = &report.hashes {
            if let Some(m) = &h.md5 {
                println!("MD5:     {m}");
            }
            if let Some(s) = &h.sha1 {
                println!("SHA-1:   {s}");
            }
            println!("SHA-256: {}", h.sha256);
        }
        println!(
            "Verification: {}",
            match report.verification.ok {
                Some(true) => "hashes match",
                Some(false) => "MISMATCH",
                None if report.verification.cancelled => "CANCELLED – image not verified",
                None => "not performed",
            }
        );
        if let Some(w) = &report.write_block {
            println!("Software write protection: {}", w.summary());
        }
        if bad > 0 {
            println!("Unreadable: {bad} sectors (filled with zeros; list in the report)");
        }
        if damaged > 0 {
            println!(
                "Damaged in the source: {damaged} bytes (zeros in the image; list in the report)"
            );
        }
        match &report.report_file {
            Some(r) => println!("Report: {r}"),
            None => println!("Report: NOT WRITTEN – keep the hashes above with the image"),
        }
        for v in &report.encryption {
            println!(
                "Encrypted: {} in {}{}",
                v.name,
                v.label,
                if v.unlocked { " (unlocked)" } else { "" }
            );
        }
        for r in &report.related {
            for f in &r.files {
                println!(
                    "{}: {f}",
                    if r.role == "decrypted" {
                        "Decrypted image"
                    } else {
                        "Encrypted image"
                    }
                );
            }
            if let Some(h) = &r.hashes {
                println!("  SHA-256: {}", h.sha256);
            }
        }
        for w in &report.warnings {
            eprintln!("Note: {w}");
        }
    }
    if report_missing {
        return Err(input(anyhow::anyhow!(
            "the acquisition report could not be written{}",
            report
                .warnings
                .iter()
                .find_map(|w| w.strip_prefix("The report could not be written"))
                .unwrap_or_default()
        )));
    }
    match report.state.as_str() {
        "done" if verify_cancelled => Err(out::unverified(anyhow::anyhow!(
            "verification cancelled – the image is complete but not verified (`flowN6 image \
             verify` checks it later)"
        ))),
        "done" if a.strict && bad > 0 => Err(validation(anyhow::anyhow!(
            "--strict: {bad} unreadable sectors"
        ))),
        "done" if a.strict && damaged > 0 => Err(validation(anyhow::anyhow!(
            "--strict: {damaged} bytes damaged in the source (zeros in the image)"
        ))),
        "done" => Ok(()),
        "cancelled" => Err(abort(anyhow::anyhow!("cancelled"))),
        _ if report.verification.ok == Some(false) => Err(validation(anyhow::anyhow!(
            "{}",
            report
                .error
                .clone()
                .unwrap_or_else(|| "Verification failed".into())
        ))),
        _ => Err(input(anyhow::anyhow!(
            "{}",
            report
                .error
                .clone()
                .unwrap_or_else(|| "Acquisition failed".into())
        ))),
    }
}

/// An expected hash as given on the command line: surrounding white space (as copied from a
/// report) removed, lower case, and exactly `len` hex digits – anything else is an input error,
/// not a mismatch.
fn parse_hex(arg: &str, s: &str, len: usize) -> anyhow::Result<String> {
    let h = s.trim().to_ascii_lowercase();
    if h.len() != len || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("{arg}: expected {len} hex digits, got `{}`", s.trim());
    }
    Ok(h)
}

fn verify(a: VerifyArgs, json: bool) -> CliResult {
    // Expected hashes: given values, otherwise the acquisition report next to the image (see
    // `flown6_acquire::reverify::find_report`).
    let given = flown6_acquire::reverify::Given {
        md5: a
            .md5
            .as_deref()
            .map(|s| parse_hex("--md5", s, 32))
            .transpose()
            .map_err(input)?,
        sha1: a
            .sha1
            .as_deref()
            .map(|s| parse_hex("--sha1", s, 40))
            .transpose()
            .map_err(input)?,
        sha256: a
            .sha256
            .as_deref()
            .map(|s| parse_hex("--sha256", s, 64))
            .transpose()
            .map_err(input)?,
    };
    let mut p = out::Progress::new(json);
    // Ctrl+C cancels in an orderly way (exit 3), like `image create`.
    let cancel = crate::cancel::begin();
    let checked = flown6_acquire::reverify::verify_existing(
        &a.image,
        a.report.as_deref(),
        &given,
        &mut |e| p.event(&e),
        &cancel,
    );
    p.finish();
    drop(cancel);
    let v = match checked {
        Ok(v) => v,
        Err(flown6_acquire::AcquireError::Cancelled) => {
            return Err(abort(anyhow::anyhow!("cancelled")));
        }
        Err(e) => return Err(input(e)),
    };
    if let Some(c) = &v.logical {
        return verify_logical_print(&v, c, json);
    }
    let (got, bad) = (&v.hashes, v.bad_bytes);
    if json {
        out::json(
            "image-verify",
            &serde_json::json!({
                "image": v.image,
                "size": v.size,
                "hashes": got,
                "expected": v.expected,
                "compared": v.compared,
                "mismatches": v.mismatches,
                "damaged": v.damaged,
                "bad_bytes": bad,
                "ok": v.ok,
                "report": v.report,
                "stored": v.stored,
            }),
        )?;
    } else {
        println!("Size:    {} bytes", v.size);
        if let Some(m) = &got.md5 {
            println!("MD5:     {m}");
        }
        if let Some(s) = &got.sha1 {
            println!("SHA-1:   {s}");
        }
        println!("SHA-256: {}", got.sha256);
        if bad > 0 {
            println!(
                "Image DAMAGED: {bad} bytes unreadable (read as zeros); see the messages above."
            );
        } else if v.damaged {
            // Every chunk could be read, but structures or stored chunk checksums do not
            // match (e.g. an E01 chunk whose Adler-32 fails): the data may have been altered.
            println!(
                "Image DAMAGED: all data readable, but {} problem(s) reported (e.g. chunks failing their stored checksum – data possibly altered); see the messages above.",
                v.damage.len()
            );
        }
        if v.compared.is_empty() {
            println!(
                "No comparison: neither an acquisition report, hashes stored in the image nor expected hashes (--md5/--sha1/--sha256)."
            );
        } else if v.mismatches.is_empty() && !v.damaged {
            println!("Verification: {} match", v.compared.join(", "));
        } else if !v.mismatches.is_empty() {
            println!("Verification: MISMATCH in {}", v.mismatches.join(", "));
        }
    }
    if !v.mismatches.is_empty() {
        return Err(validation(anyhow::anyhow!(
            "Hashes differ: {}",
            v.mismatches.join(", ")
        )));
    }
    if v.damaged {
        return Err(validation(anyhow::anyhow!(
            "Image damaged ({bad} bytes unreadable)"
        )));
    }
    Ok(())
}

/// Output of `image verify` for a logical container (see
/// [`flown6_acquire::logical::verify_logical_container`]).
fn verify_logical_print(
    v: &flown6_acquire::reverify::Outcome,
    c: &flown6_acquire::logical::LogicalCheck,
    json: bool,
) -> CliResult {
    let expected = v.expected.sha256.as_str();
    let overall = v.overall_match;
    let compared = !v.compared.is_empty();
    let ok = v.ok;
    if json {
        out::json(
            "image-verify",
            &serde_json::json!({
                "image": v.image,
                "logical": c,
                "hashes": { "sha256": c.list_sha256 },
                "expected": { "sha256": expected },
                "overall_match": overall,
                "ok": ok,
                "report": v.report,
            }),
        )?;
    } else {
        println!("Files:   {} ({} bytes)", c.files, c.bytes);
        if c.empty_folders > 0 {
            println!("Empty folders: {}", c.empty_folders);
        }
        println!(
            "Overall hash (SHA-256 over the sorted lines \"path SHA-256\"): {}",
            c.list_sha256
        );
        match &c.list {
            Some(l) => println!(
                "Hash list {l}: {} match, {} differ, {} missing in the container, {} not listed",
                c.matched,
                c.mismatched.len(),
                c.missing.len(),
                c.unlisted.len()
            ),
            None => {
                println!("No hash list (<name>.files.csv) found: files not compared one by one.")
            }
        }
        if let Some(n) = c.stored_checked {
            println!(
                "Hashes stored in the container (aff4:hash): {n} files compared, {} differ",
                c.stored_mismatched.len()
            );
        }
        let show = |what: &str, v: &[String]| {
            for x in v.iter().take(20) {
                println!("  {what}: {x}");
            }
            if v.len() > 20 {
                println!("  … {} more", v.len() - 20);
            }
        };
        show("differs", &c.mismatched);
        show("missing", &c.missing);
        show("not listed", &c.unlisted);
        show("not readable", &c.unreadable);
        show(
            "differs from the hash stored in the container",
            &c.stored_mismatched,
        );
        match overall {
            Some(true) => println!("Overall hash: match"),
            Some(false) => println!("Overall hash: MISMATCH (expected {expected})"),
            None => {}
        }
        if !compared {
            println!(
                "No comparison: neither a hash list, an acquisition report nor an expected hash (--sha256)."
            );
        } else if ok {
            println!("Verification: match");
        }
    }
    if !c.ok() || overall == Some(false) {
        return Err(validation(anyhow::anyhow!(
            "Verification failed: {} differ, {} missing, {} not listed, {} not readable{}",
            c.mismatched
                .iter()
                .chain(&c.stored_mismatched)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            c.missing.len(),
            c.unlisted.len(),
            c.unreadable.len(),
            if overall == Some(false) {
                ", overall hash differs"
            } else {
                ""
            }
        )));
    }
    Ok(())
}

fn scan(a: ScanArgs, json: bool) -> CliResult {
    let src = flown6_acquire::open_source(&a.source).map_err(input)?;
    let keys = super::keys();
    let (_, found) = flown6_acquire::crypt::scan_source(src, &keys).map_err(input)?;
    let vols = flown6_acquire::crypt::volumes(&found);
    if json {
        for v in &vols {
            out::jsonl(v)?;
        }
    } else if vols.is_empty() {
        println!("No encrypted volumes detected.");
    }
    for v in vols.iter().filter(|_| !json) {
        println!(
            "{:<20} {:<12} {:>10}  {}",
            v.label,
            v.name,
            human(v.len),
            v.cipher.as_deref().unwrap_or("")
        );
        if let Some(id) = &v.id {
            println!("  Identifier:  {id}");
        }
        if !v.protectors.is_empty() {
            let p: Vec<String> = v
                .protectors
                .iter()
                .map(|p| flown6_image::crypt::kind_label(p))
                .collect();
            println!("  Protectors:  {}", p.join(", "));
        }
        if v.unlocked {
            println!(
                "  Unlocked with {}",
                flown6_image::crypt::kind_label(v.unlocked_with.as_deref().unwrap_or("?"))
            );
        } else if let Some(e) = &v.error {
            println!("  {e}");
        }
    }
    // Same exit code with and without `--json`.
    if !keys.is_empty() && !vols.is_empty() && !vols.iter().any(|v| v.unlocked) {
        return Err(validation(anyhow::anyhow!(
            "no volume unlocked with the given keys"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_hex;

    /// Expected hashes copied with white space or in upper case are accepted; wrong lengths and
    /// non-hex values are input errors instead of a reported mismatch.
    #[test]
    fn expected_hashes_are_validated() {
        let md5 = "80D528C7".repeat(4);
        assert_eq!(
            parse_hex("--md5", &format!(" {md5}\n"), 32).expect("valid"),
            md5.to_ascii_lowercase()
        );
        assert!(parse_hex("--md5", "zz", 32).is_err());
        assert!(parse_hex("--sha256", "f4e9", 64).is_err());
        assert!(parse_hex("--sha1", &"g".repeat(40), 40).is_err());
    }
}
