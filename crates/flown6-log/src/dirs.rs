//! Configuration folder of FLOW: the one place that resolves it (also for the diagnostic log).

use std::path::PathBuf;

/// Environment variable that sets the configuration folder.
pub const CONFIG_ENV: &str = "FLOWN6_CONFIG_DIR";

/// Portable mode: if `portable.txt` lies next to the program, settings, "recently opened" and the
/// diagnostic log stay in the folder `flown6-data/` next to it (USB stick, network drive) instead
/// of in the user profile.
pub fn portable_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    dir.join("portable.txt")
        .is_file()
        .then(|| dir.join("flown6-data"))
}

/// The user's own configuration folder of the system, whatever options and environment say
/// (`%APPDATA%\flown6`, `~/.config/flown6`, `~/Library/Application Support/flown6`).
pub fn system_config_dir() -> Option<PathBuf> {
    let os = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let dir = if cfg!(windows) {
        os("APPDATA")
    } else if cfg!(target_os = "macos") {
        os("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        os("XDG_CONFIG_HOME").or_else(|| os("HOME").map(|h| h.join(".config")))
    };
    dir.map(|d| d.join("flown6"))
}

/// `FLOWN6_CONFIG_DIR`, else portable mode, else the system's folder.
pub fn config_dir() -> Option<PathBuf> {
    env_config_dir()
        .or_else(portable_dir)
        .or_else(system_config_dir)
}

/// `FLOWN6_CONFIG_DIR` if set and not empty.
pub fn env_config_dir() -> Option<PathBuf> {
    std::env::var_os(CONFIG_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Every folder a configuration may be in (environment, portable, system), without duplicates.
pub fn all_config_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    for d in [env_config_dir(), portable_dir(), system_config_dir()]
        .into_iter()
        .flatten()
    {
        if !v.contains(&d) {
            v.push(d);
        }
    }
    v
}
