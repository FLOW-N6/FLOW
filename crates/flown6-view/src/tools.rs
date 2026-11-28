//! External programs FLOW uses but does not ship by default (ADR 0074): ffmpeg.
//!
//! ffmpeg decodes H.264, HEVC and AAC, formats covered by patents in some countries. The standard
//! packages therefore do not contain it; the user fetches it on request:
//!
//! - **Download** (Windows x64): a pinned release build by Gyan Doshi (gyan.dev, linked from
//!   ffmpeg.org), SHA-256 checked, only `bin/ffmpeg.exe` plus its licence and readme are kept. Only
//!   after a click in FLOW; FLOW opens no connection on its own.
//! - **Choose file**: an `ffmpeg(.exe)` or a build ZIP from anywhere (offline workstations). It must
//!   answer `-version` like ffmpeg.
//! - Linux/macOS: the package manager (`apt install ffmpeg`, `brew install ffmpeg`); FLOW only shows
//!   the command.
//!
//! Stored in `<configuration folder>/tools/ffmpeg/` (portable mode: `flown6-data/tools/ffmpeg/`).
//! At start, [`apply_env`] sets `FLOWN6_FFMPEG` to it; processing children and `flowN6 contribute`
//! get it via [`child_env`], so a download applies to the next run without restarting FLOW.

use crate::ViewOptions;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Environment variable that names the ffmpeg to use (read by the engine, the AI audio decoder and
/// `truth extract`).
pub const ENV_FFMPEG: &str = "FLOWN6_FFMPEG";

/// Pinned download for Windows x64.
pub struct Offer {
    pub version: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    /// Folder inside the ZIP.
    pub root: &'static str,
    pub builder: &'static str,
    pub page: &'static str,
    pub license: &'static str,
}

/// FFmpeg 9.0.2 "essentials" by Gyan Doshi, GitHub release of GyanD/codexffmpeg (the release
/// builds behind https://www.gyan.dev/ffmpeg/builds/; hash checked on 2026-11-18).
pub const WINDOWS_OFFER: Offer = Offer {
    version: "9.0.2",
    url: "https://github.com/GyanD/codexffmpeg/releases/download/9.0.2/ffmpeg-9.0.2-essentials_build.zip",
    sha256: "60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba",
    size: 114_768_076,
    root: "ffmpeg-9.0.2-essentials_build",
    builder: "Gyan Doshi (gyan.dev)",
    page: "https://www.gyan.dev/ffmpeg/builds/",
    license: "GPL-3.0-or-later",
};

fn exe(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

/// `<configuration folder>/tools/ffmpeg`.
pub fn ffmpeg_dir(base: &ViewOptions) -> Option<PathBuf> {
    crate::launcher::config_dir(base).map(|d| d.join("tools").join("ffmpeg"))
}

/// ffmpeg fetched or chosen in FLOW, if present.
pub fn installed_ffmpeg(base: &ViewOptions) -> Option<PathBuf> {
    ffmpeg_dir(base)
        .map(|d| d.join(exe("ffmpeg")))
        .filter(|p| p.is_file())
}

/// ffmpeg shipped next to the program (packages built with `--ffmpeg`).
pub fn bundled_ffmpeg() -> Option<PathBuf> {
    crate::launcher::program_dirs()
        .into_iter()
        .map(|d| d.join(exe("ffmpeg")))
        .find(|p| p.is_file())
}

fn current() -> &'static Mutex<Option<PathBuf>> {
    static C: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// `FLOWN6_FFMPEG` was set by [`apply_env`] from the tools folder, not by the user: it then follows
/// [`install`] and [`remove`] instead of overriding them.
static ENV_FROM_TOOLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `FLOWN6_FFMPEG` as set by the user (not by [`apply_env`]).
fn user_env() -> Option<std::ffi::OsString> {
    if ENV_FROM_TOOLS.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    std::env::var_os(ENV_FFMPEG)
}

fn set_current(p: Option<PathBuf>) {
    *current().lock().unwrap_or_else(|e| e.into_inner()) = p;
}

/// At program start, before any other thread: the ffmpeg from the tools folder becomes
/// `FLOWN6_FFMPEG`, unless that is set or an ffmpeg ships next to the program.
pub fn apply_env(base: &ViewOptions) {
    if std::env::var_os(ENV_FFMPEG).is_some() || bundled_ffmpeg().is_some() {
        return;
    }
    if let Some(p) = installed_ffmpeg(base) {
        // SAFETY: called as the first statement of main/run, before any thread exists.
        unsafe { std::env::set_var(ENV_FFMPEG, &p) };
        ENV_FROM_TOOLS.store(true, std::sync::atomic::Ordering::Relaxed);
        set_current(Some(p));
    }
}

/// For child processes (processing, `flowN6 contribute`): an ffmpeg fetched after start.
/// After [`remove`] a child no longer inherits the deleted path that [`apply_env`] set.
pub fn child_env(cmd: &mut std::process::Command) {
    if user_env().is_some() {
        return;
    }
    match current().lock().ok().and_then(|c| c.clone()) {
        Some(p) => {
            cmd.env(ENV_FFMPEG, p);
        }
        None if ENV_FROM_TOOLS.load(std::sync::atomic::Ordering::Relaxed) => {
            cmd.env_remove(ENV_FFMPEG);
        }
        None => {}
    }
}

/// First line of `ffmpeg -version`, if the program answers like ffmpeg.
pub fn ffmpeg_version(bin: &Path) -> Option<String> {
    // Starting ffmpeg costs 0.1–0.3 s and the start pages ask on every load: remembered per file
    // while its size and modification time stay the same (a file not found is asked again).
    type Cache = std::sync::Mutex<
        std::collections::HashMap<PathBuf, ((u64, Option<std::time::SystemTime>), Option<String>)>,
    >;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let stamp = std::fs::metadata(bin)
        .ok()
        .map(|m| (m.len(), m.modified().ok()));
    let cache = CACHE.get_or_init(Default::default);
    if let Some(stamp) = stamp
        && let Some((s, v)) = cache.lock().ok().and_then(|c| c.get(bin).cloned())
        && s == stamp
    {
        return v;
    }
    let v = probe_ffmpeg_version(bin);
    if let Some(stamp) = stamp
        && let Ok(mut c) = cache.lock()
    {
        c.insert(bin.to_path_buf(), (stamp, v.clone()));
    }
    v
}

fn probe_ffmpeg_version(bin: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("-version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    crate::launcher::no_console_window(&mut cmd);
    let out = cmd.output().ok()?;
    let first = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .to_string();
    (out.status.success() && first.starts_with("ffmpeg version ")).then_some(first)
}

/// Which ffmpeg a run would use, and where it comes from.
pub fn resolve(base: &ViewOptions) -> Option<(PathBuf, &'static str)> {
    if let Some(p) = current().lock().ok().and_then(|c| c.clone()) {
        return Some((p, "tools"));
    }
    if let Some(p) = user_env().map(PathBuf::from) {
        return Some((p, "env"));
    }
    if let Some(p) = bundled_ffmpeg() {
        return Some((p, "bundled"));
    }
    if let Some(p) = installed_ffmpeg(base) {
        return Some((p, "tools"));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(exe("ffmpeg")))
        .find(|p| p.is_file())
        .map(|p| (p, "path"))
}

/// The user chose "later" or "never" for the question at the first start.
fn declined_file(base: &ViewOptions) -> Option<PathBuf> {
    ffmpeg_dir(base).map(|d| d.with_file_name("ffmpeg-declined"))
}

pub fn declined(base: &ViewOptions) -> bool {
    declined_file(base).is_some_and(|p| p.is_file())
}

pub fn set_declined(base: &ViewOptions, on: bool) -> std::io::Result<()> {
    let Some(p) = declined_file(base) else {
        return Ok(());
    };
    if on {
        std::fs::create_dir_all(p.parent().unwrap_or(Path::new(".")))?;
        std::fs::write(p, b"")
    } else {
        match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// Installs `bin` (already checked) with its accompanying files into the tools folder, replacing an
/// earlier one; `extra` are (file name, content), e.g. licence and readme of the build.
pub fn install(
    base: &ViewOptions,
    bin: &[u8],
    extra: &[(&str, Vec<u8>)],
    source: &str,
) -> std::io::Result<PathBuf> {
    let dir = ffmpeg_dir(base).ok_or_else(|| std::io::Error::other("No configuration folder"))?;
    let tmp = dir.with_file_name("ffmpeg.part");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let target = tmp.join(exe("ffmpeg"));
    std::fs::write(&target, bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
    }
    for (name, content) in extra {
        std::fs::write(tmp.join(name), content)?;
    }
    std::fs::write(tmp.join("SOURCE.txt"), source)?;
    if ffmpeg_version(&target).is_none() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(std::io::Error::other(
            "The file does not run as ffmpeg (ffmpeg -version)",
        ));
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&tmp, &dir)?;
    let path = dir.join(exe("ffmpeg"));
    set_current(Some(path.clone()));
    let _ = set_declined(base, false);
    Ok(path)
}

pub fn remove(base: &ViewOptions) -> std::io::Result<()> {
    set_current(None);
    match ffmpeg_dir(base) {
        Some(d) if d.is_dir() => std::fs::remove_dir_all(d),
        _ => Ok(()),
    }
}

/// Accompanying files of a build: (file name, content).
pub type Extra = Vec<(&'static str, Vec<u8>)>;

/// Largest file taken from a ZIP (ffmpeg.exe of current builds: ~110 MB).
const MAX_MEMBER: u64 = 512 << 20;

/// ffmpeg(.exe), LICENSE and README.txt from a build ZIP (Gyan, BtbN: `<root>/bin/ffmpeg.exe`).
/// `root`: expected top folder, or any if `None`.
pub fn from_zip(zip: &Path, root: Option<&str>) -> std::io::Result<(Vec<u8>, Extra)> {
    use std::io::Read;
    let mut z = zip::ZipArchive::new(std::fs::File::open(zip)?).map_err(std::io::Error::other)?;
    let mut bin = None;
    let mut extra = vec![];
    for i in 0..z.len() {
        let mut f = z.by_index(i).map_err(std::io::Error::other)?;
        if !f.is_file() || f.size() > MAX_MEMBER {
            continue;
        }
        let name = f.name().map_err(std::io::Error::other)?.to_string();
        let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() < 2 || root.is_some_and(|r| parts[0] != r) {
            continue;
        }
        let rest = &parts[1..];
        let target: Option<&'static str> = match rest {
            ["bin", b] if b.eq_ignore_ascii_case(&exe("ffmpeg")) => Some("bin"),
            ["LICENSE"] | ["LICENSE.txt"] => Some("LICENSE.txt"),
            ["README.txt"] => Some("README.txt"),
            _ => None,
        };
        let Some(target) = target else { continue };
        let mut data = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut data)?;
        if target == "bin" {
            bin = Some(data);
        } else {
            extra.push((target, data));
        }
    }
    let bin = bin.ok_or_else(|| {
        std::io::Error::other(format!("No bin/{name} in the ZIP", name = exe("ffmpeg")))
    })?;
    Ok((bin, extra))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn zip_takes_only_binary_licence_and_readme() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let o: zip::write::SimpleFileOptions = Default::default();
        let bin = exe("ffmpeg");
        for (name, data) in [
            (format!("r/bin/{bin}"), "BIN"),
            (format!("r/bin/{}", exe("ffplay")), "PLAY"),
            ("r/LICENSE".into(), "GPL"),
            ("r/README.txt".into(), "readme"),
            ("r/doc/x.html".into(), "doc"),
            (format!("other/bin/{bin}"), "WRONG"),
        ] {
            z.start_file(name, o).unwrap();
            z.write_all(data.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        let (b, extra) = from_zip(&p, Some("r")).unwrap();
        assert_eq!(b, b"BIN");
        let mut names: Vec<_> = extra.iter().map(|(n, _)| *n).collect();
        names.sort();
        assert_eq!(names, ["LICENSE.txt", "README.txt"]);
        assert!(from_zip(&p, Some("missing")).is_err());
    }

    #[test]
    fn declined_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let base = ViewOptions {
            config_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        assert!(!declined(&base));
        set_declined(&base, true).unwrap();
        assert!(declined(&base));
        set_declined(&base, false).unwrap();
        assert!(!declined(&base));
        assert!(installed_ffmpeg(&base).is_none());
    }
}
