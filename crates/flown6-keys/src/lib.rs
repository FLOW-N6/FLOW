//! Where saved API keys live (ADR 0077): language models of FLOW Identify and the agent search,
//! services for transcription and translation.
//!
//! A saved key goes into the key store of the operating system (Windows Credential Manager, macOS
//! Keychain, Secret Service on Linux). Only where there is none – a Linux without a desktop
//! session, a configuration folder set explicitly – it falls back to the file `keys.json` in the
//! configuration folder (0600), and the UI says so. In portable mode nothing is ever written next
//! to the program: with a system key store the key stays on the computer it was typed on, without
//! one it is not saved.
//!
//! `keys.json` is also the index: which name has a saved key and the address the key belongs to
//! (a key is never sent to another address). With the system key store the file holds no key.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// Forces the place for saved keys: `os`, `file` or `off`.
pub const STORE_ENV: &str = "FLOWN6_KEY_STORE";

/// Name under which the keys appear in the system key store (account = provider or service).
const SERVICE: &str = "FLOW model key";
const INDEX_FILE: &str = "keys.json";

/// Portable mode: if `portable.txt` lies next to the program, settings and
/// "recently opened" stay in the folder `flown6-data/` next to it (USB stick, network drive) instead of in the
/// user profile.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Key store of the operating system.
    Os,
    /// `keys.json` in the configuration folder, unencrypted.
    File,
    /// Keys are not saved here.
    None,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Os => "os",
            Kind::File => "file",
            Kind::None => "none",
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Item {
    /// Address the key belongs to (own server); empty for the providers with a fixed address.
    #[serde(skip_serializing_if = "String::is_empty")]
    base_url: String,
    /// The key itself, only with [`Kind::File`].
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
}

type Index = BTreeMap<String, Item>;

/// Where saved keys of a configuration folder live.
#[derive(Debug, Clone)]
pub struct KeyStore {
    kind: Kind,
    dir: Option<PathBuf>,
}

impl KeyStore {
    /// The store for a configuration folder. The system key store belongs to the user, not to a
    /// folder: it is used for the user's own configuration folder and in portable mode. A folder
    /// set explicitly (option, `FLOWN6_CONFIG_DIR`; tests) keeps its keys with it, in the file.
    pub fn for_dir(dir: Option<&Path>) -> Self {
        let portable = dir.is_some() && portable_dir().as_deref() == dir;
        let own = dir.is_some() && system_config_dir().as_deref() == dir;
        let forced = std::env::var(STORE_ENV)
            .ok()
            .map(|v| v.trim().to_ascii_lowercase());
        let kind = match (forced.as_deref(), dir) {
            (_, None) | (Some("off" | "none"), _) => Kind::None,
            (Some("file"), _) => Kind::File,
            (Some("os"), _) => {
                if os::available() {
                    Kind::Os
                } else {
                    Kind::None
                }
            }
            _ if (own || portable) && os::available() => Kind::Os,
            _ if portable => Kind::None,
            _ => Kind::File,
        };
        Self::with_kind(kind, dir)
    }

    pub fn with_kind(kind: Kind, dir: Option<&Path>) -> Self {
        KeyStore {
            kind,
            dir: dir.map(Path::to_path_buf),
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The index, loaded strictly: missing = empty; damaged = set aside as
    /// `keys.json.damaged-<timestamp>` (kept, warning on stderr), then empty; not readable =
    /// error, so that a save never overwrites what could not be read.
    fn index_strict(&self) -> Result<Index, String> {
        let Some(d) = self.dir.as_ref() else {
            return Ok(Index::new());
        };
        let loaded = flown6_guard::files::load_strict(&d.join(INDEX_FILE), |b| {
            serde_json::from_slice::<Index>(b).map_err(|e| e.to_string())
        })
        .map_err(|e| e.to_string())?;
        if let Some(w) = &loaded.warning {
            eprintln!("Saved keys: {w}");
        }
        Ok(loaded.value.unwrap_or_default())
    }

    /// The index for lookups; an unreadable one counts as empty (nothing is written).
    fn index(&self) -> Index {
        self.index_strict().unwrap_or_default()
    }

    fn write_index(&self, ix: &Index) -> Result<(), String> {
        let dir = self.dir.as_ref().ok_or("No configuration folder")?;
        let path = dir.join(INDEX_FILE);
        if ix.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let bytes = serde_json::to_vec_pretty(ix).map_err(|e| e.to_string())?;
        write_private(&path, &bytes).map_err(|e| e.to_string())
    }

    /// The saved key of a provider, if it belongs to this address.
    pub fn get(&self, provider: &str, base_url: Option<&str>) -> Option<String> {
        let ix = self.index();
        let item = ix.get(provider)?;
        if item.base_url != base_url.unwrap_or_default() {
            return None;
        }
        match self.kind {
            // A key left in the file by an earlier run without a system key store still counts.
            Kind::Os => os::get(provider)
                .ok()
                .flatten()
                .or_else(|| item.key.clone()),
            Kind::File | Kind::None => item.key.clone(),
        }
        .filter(|k| !k.is_empty())
    }

    /// Saves the key of a provider (for the own server: bound to its address).
    pub fn set(&self, provider: &str, base_url: Option<&str>, key: &str) -> Result<(), String> {
        let mut ix = self.index_strict()?;
        let mut item = Item {
            base_url: base_url.unwrap_or_default().to_string(),
            key: None,
        };
        match self.kind {
            Kind::None => return Err("Keys are not saved here".into()),
            Kind::Os => os::set(provider, key)?,
            Kind::File => item.key = Some(key.to_string()),
        }
        ix.insert(provider.to_string(), item);
        self.write_index(&ix)
    }

    /// Removes the saved key of a provider, wherever it lies. `true` if there was one.
    pub fn forget(&self, provider: &str) -> Result<bool, String> {
        let mut ix = self.index_strict()?;
        let had = ix.remove(provider).is_some();
        if self.kind == Kind::Os {
            os::delete(provider)?;
        }
        if had {
            self.write_index(&ix)?;
        }
        Ok(had)
    }

    /// For the UI: the providers with a saved key and the address it belongs to (empty for the
    /// cloud providers). Never the keys. With the system key store an entry counts only if the key
    /// is really there (the user may have removed it there, or the folder came from elsewhere).
    pub fn saved(&self) -> BTreeMap<String, String> {
        self.index()
            .into_iter()
            .filter(|(p, item)| match self.kind {
                Kind::Os => item.key.is_some() || os::get(p).ok().flatten().is_some(),
                Kind::File | Kind::None => item.key.is_some(),
            })
            .map(|(p, item)| (p, item.base_url))
            .collect()
    }

    /// Takes over a key from an older configuration file (`identify.json`, `agent.json`). `false`:
    /// it could not be saved and stays where it is.
    pub fn adopt(&self, provider: &str, base_url: Option<&str>, key: &str) -> bool {
        self.set(provider, base_url, key).is_ok()
    }
}

/// Writes atomically; on Unix readable only by the user (the file may hold a key). One
/// implementation for all settings files, see [`flown6_guard::files`].
pub use flown6_guard::files::write_private;

/// The key store of the operating system. Every call runs on its own thread: the Secret Service
/// client blocks on D-Bus and must not do so on a worker of the async runtime.
mod os {
    use super::{Duration, OnceLock, SERVICE};

    /// A call may wait for the user (unlock prompt of the key ring).
    const CALL: Duration = Duration::from_secs(120);
    /// The check whether there is a store at all must not hold up the page.
    const PROBE: Duration = Duration::from_secs(10);

    fn run<T: Send + 'static>(
        wait: Duration,
        f: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("key-store".into())
            .spawn(move || {
                let _ = tx.send(f());
            })
            .map_err(|e| e.to_string())?;
        rx.recv_timeout(wait)
            .map_err(|_| "The system key store did not answer".to_string())?
    }

    fn lookup(name: &str) -> Result<Option<String>, String> {
        let e = keyring::Entry::new(SERVICE, name).map_err(|e| e.to_string())?;
        match e.get_password() {
            Ok(k) => Ok(Some(k)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Is there a working key store? Asked once per run.
    pub fn available() -> bool {
        static A: OnceLock<bool> = OnceLock::new();
        *A.get_or_init(|| run(PROBE, || lookup("probe")).is_ok())
    }

    pub fn get(name: &str) -> Result<Option<String>, String> {
        let name = name.to_string();
        run(CALL, move || lookup(&name))
    }

    pub fn set(name: &str, key: &str) -> Result<(), String> {
        let (name, key) = (name.to_string(), key.to_string());
        run(CALL, move || {
            keyring::Entry::new(SERVICE, &name)
                .and_then(|e| e.set_password(&key))
                .map_err(|e| format!("The system key store refused the key: {e}"))
        })
    }

    pub fn delete(name: &str) -> Result<(), String> {
        let name = name.to_string();
        run(CALL, move || {
            match keyring::Entry::new(SERVICE, &name).and_then(|e| e.delete_credential()) {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn file_store_binds_the_key_to_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let s = KeyStore::with_kind(Kind::File, Some(dir.path()));
        assert!(s.saved().is_empty());
        s.set("anthropic", None, "sk-a").unwrap();
        s.set("local", Some("http://10.0.0.5:1234/v1"), "sk-l")
            .unwrap();
        assert_eq!(s.get("anthropic", None).as_deref(), Some("sk-a"));
        assert_eq!(
            s.get("local", Some("http://10.0.0.5:1234/v1")).as_deref(),
            Some("sk-l")
        );
        // Never to another address.
        assert_eq!(s.get("local", Some("http://evil.example/v1")), None);
        assert_eq!(s.saved().get("local").unwrap(), "http://10.0.0.5:1234/v1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(INDEX_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "keys.json readable by others");
        }
        assert!(s.forget("anthropic").unwrap());
        assert!(!s.forget("anthropic").unwrap());
        assert!(s.forget("local").unwrap());
        // Nothing left: the file goes too.
        assert!(!dir.path().join(INDEX_FILE).exists());
    }

    #[test]
    fn no_store_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let s = KeyStore::with_kind(Kind::None, Some(dir.path()));
        assert!(s.set("openai", None, "sk-x").is_err());
        assert!(!dir.path().join(INDEX_FILE).exists());
        assert_eq!(s.get("openai", None), None);
    }

    #[test]
    fn a_damaged_index_is_kept_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(INDEX_FILE);
        std::fs::write(&path, b"{ broken").unwrap();
        let s = KeyStore::with_kind(Kind::File, Some(dir.path()));
        s.set("openai", None, "sk-new").unwrap();
        assert_eq!(s.get("openai", None).as_deref(), Some("sk-new"));
        let kept: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("keys.json.damaged-"))
            .collect();
        assert_eq!(kept.len(), 1, "damaged index kept aside");
        assert_eq!(
            std::fs::read(dir.path().join(&kept[0])).unwrap(),
            b"{ broken"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_index_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        // A folder in place of the file: not readable as a file, also when run as root.
        std::fs::create_dir(dir.path().join(INDEX_FILE)).unwrap();
        let s = KeyStore::with_kind(Kind::File, Some(dir.path()));
        assert!(s.set("openai", None, "sk-new").is_err());
        assert!(s.forget("openai").is_err());
        assert!(dir.path().join(INDEX_FILE).is_dir());
    }

    #[test]
    fn an_explicit_folder_keeps_its_keys_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(KeyStore::for_dir(Some(dir.path())).kind(), Kind::File);
        assert_eq!(KeyStore::for_dir(None).kind(), Kind::None);
    }

    /// The real key store of this system (Credential Manager, Keychain, Secret Service). Ignored:
    /// it writes into the user's own store and a Linux without a desktop session has none. Run it
    /// on the platform in question: `cargo test -p flown6-keys os_store -- --ignored`.
    #[test]
    #[ignore]
    fn os_store_round_trip() {
        assert!(os::available(), "no system key store on this computer");
        let dir = tempfile::tempdir().unwrap();
        let s = KeyStore::with_kind(Kind::Os, Some(dir.path()));
        let _ = s.forget("selftest");
        s.set("selftest", Some("http://a/v1"), "sk-selftest")
            .unwrap();
        assert_eq!(
            s.get("selftest", Some("http://a/v1")).as_deref(),
            Some("sk-selftest")
        );
        assert_eq!(s.get("selftest", Some("http://b/v1")), None);
        // The index names the provider, the key is in the system store only.
        let index = std::fs::read_to_string(dir.path().join(INDEX_FILE)).unwrap();
        assert!(
            index.contains("selftest") && !index.contains("sk-selftest"),
            "{index}"
        );
        assert_eq!(s.saved().get("selftest").unwrap(), "http://a/v1");
        assert!(s.forget("selftest").unwrap());
        assert_eq!(s.get("selftest", Some("http://a/v1")), None);
        assert_eq!(os::get("selftest").unwrap(), None);
    }
}
