//! `<config>/net/net.json`: network mode settings of this machine.
//!
//! A machine can be an orchestrator (it knows nodes, [`NetConfig::nodes`]) and at the same time a
//! node (it accepts jobs from paired orchestrators, [`NetConfig::peers`]). Shares map logical
//! names to local paths: jobs name paths as `share:<name>/<relative>`; only the executing machine
//! turns that into a path of its own.

use crate::{NetError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

pub const FORMAT: &str = "flown6-net/1";
pub const SHARE_PREFIX: &str = "share:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Create disk images.
    Imager,
    /// Processing: image → case file of an exhibit.
    Processor,
    /// FLOW Identify (artifact search).
    Agent,
    /// Manage cases: case index, notes, viewer API.
    Case,
    /// AI services (ADR 0071): transcription and translation for other machines, e.g. on the
    /// one machine with a graphics card.
    Ai,
}

impl Role {
    pub const ALL: [Role; 5] = [
        Role::Imager,
        Role::Processor,
        Role::Agent,
        Role::Case,
        Role::Ai,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Imager => "imager",
            Role::Processor => "processor",
            Role::Agent => "agent",
            Role::Case => "case",
            Role::Ai => "ai",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    /// Logical name, e.g. `cases`: letters, digits, `-`, `_`.
    pub name: String,
    /// Path on this machine, e.g. `\\nas\cases`, `Z:\`, `/mnt/cases`.
    pub path: String,
}

/// A node that this orchestrator uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeEntry {
    /// Identifier (from the fingerprint).
    pub id: String,
    pub name: String,
    /// `host:port`.
    pub addr: String,
    /// SHA-256 of the certificate (hex), confirmed during pairing.
    pub fingerprint: String,
    #[serde(default)]
    pub roles: Vec<Role>,
    pub paired_ms: i64,
}

/// An orchestrator that may give jobs to this node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerEntry {
    pub id: String,
    pub name: String,
    pub fingerprint: String,
    pub paired_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetConfig {
    pub format: String,
    /// Network mode on.
    #[serde(default)]
    pub enabled: bool,
    /// Name of this machine in network mode.
    #[serde(default)]
    pub name: String,
    /// Offer this machine as a node.
    #[serde(default)]
    pub serve: bool,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Roles as a node.
    #[serde(default = "default_roles")]
    pub roles: Vec<Role>,
    /// This many processing jobs at the same time when this machine works as a node;
    /// [`AUTO_SLOTS`] (0): automatic, from cores and free memory like the local limit of
    /// concurrent runs (ADR 0075). Files written before "automatic" existed hold an explicit
    /// number (the old default 1); they keep it until it is changed.
    #[serde(default = "default_slots")]
    pub process_slots: u32,
    #[serde(default)]
    pub shares: Vec<Share>,
    /// Paired orchestrators may also image (and browse) the disk this node runs from (its
    /// system or boot disk). Off by default: otherwise an orchestrator could read the node's
    /// whole file system, including its own keys and other users' files.
    #[serde(default)]
    pub allow_remote_system_disk: bool,
    #[serde(default)]
    pub nodes: Vec<NodeEntry>,
    #[serde(default)]
    pub peers: Vec<PeerEntry>,
    /// Case folders whose case node this machine is (local paths).
    #[serde(default)]
    pub adopted: Vec<String>,
}

fn default_port() -> u16 {
    crate::DEFAULT_PORT
}

fn default_roles() -> Vec<Role> {
    vec![Role::Processor, Role::Case]
}

/// [`NetConfig::process_slots`]: decided by the machine (cores, free memory).
pub const AUTO_SLOTS: u32 = 0;
/// Upper bound of [`NetConfig::process_slots`] set by hand.
pub const MAX_SLOTS: u32 = 16;

fn default_slots() -> u32 {
    AUTO_SLOTS
}

/// A requested number of processing slots as stored: 0 stays automatic, others 1..=[`MAX_SLOTS`].
pub fn clamp_slots(n: u32) -> u32 {
    n.min(MAX_SLOTS)
}

impl Default for NetConfig {
    fn default() -> Self {
        NetConfig {
            format: FORMAT.into(),
            enabled: false,
            name: crate::host_name(),
            serve: false,
            port: default_port(),
            roles: default_roles(),
            process_slots: default_slots(),
            shares: vec![],
            allow_remote_system_disk: false,
            nodes: vec![],
            peers: vec![],
            adopted: vec![],
        }
    }
}

pub fn config_path(net_dir: &Path) -> PathBuf {
    net_dir.join("net.json")
}

/// Valid share name.
pub fn valid_share_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Without trailing `/` (but `/` itself stays).
fn trim_slashes(mut s: String) -> String {
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

/// Byte offset in `path` right after `root` if `path` is `root` or lies below it (both with `/`
/// as separator). With `fold` case-insensitive. Lowercasing can change the byte length (and even
/// the number of characters) of a name (`İ` → `i̇`, `ẞ` → `ß`), so the comparison runs over the
/// lowercased characters and the offset is taken in the original, never from a lowercased copy.
fn below_root(path: &str, root: &str, fold: bool) -> Option<usize> {
    let end = if fold {
        prefix_end(path, root, char::to_lowercase)
    } else {
        prefix_end(path, root, std::iter::once)
    }?;
    (end == path.len() || root.ends_with('/') || path[end..].starts_with('/')).then_some(end)
}

/// Byte offset in `path` after the shortest run of whole characters whose mapped characters
/// equal those of `root`.
fn prefix_end<I: Iterator<Item = char>>(
    path: &str,
    root: &str,
    map: impl Fn(char) -> I,
) -> Option<usize> {
    let mut want = root.chars().flat_map(&map).peekable();
    for (i, pc) in path.char_indices() {
        if want.peek().is_none() {
            return Some(i);
        }
        for c in map(pc) {
            if want.next() != Some(c) {
                return None;
            }
        }
    }
    want.peek().is_none().then_some(path.len())
}

impl NetConfig {
    pub fn load(net_dir: &Path) -> NetConfig {
        NetConfig::load_strict(net_dir).unwrap_or_default()
    }

    /// Like [`NetConfig::load`], but tells "file missing" (default) apart from "not readable" or
    /// "damaged". Whoever changes the settings and writes them back must know this: otherwise a
    /// single read error (network drive gone, file briefly locked) would replace all paired
    /// nodes, orchestrators and shares with the default.
    pub fn load_strict(net_dir: &Path) -> Result<NetConfig> {
        let path = config_path(net_dir);
        let b = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(NetConfig::default()),
            Err(e) => {
                return Err(NetError::Other(format!(
                    "{} not readable: {e}",
                    path.display()
                )));
            }
        };
        let mut c: NetConfig = serde_json::from_slice(&b)
            .map_err(|e| NetError::Other(format!("{} is damaged: {e}", path.display())))?;
        if c.format != FORMAT {
            return Err(NetError::Other(format!(
                "{}: unknown format “{}”",
                path.display(),
                c.format
            )));
        }
        if c.name.trim().is_empty() {
            c.name = crate::host_name();
        }
        Ok(c)
    }

    pub fn save(&self, net_dir: &Path) -> Result<()> {
        let b = serde_json::to_vec_pretty(self).map_err(|e| NetError::Other(e.to_string()))?;
        write_private(&config_path(net_dir), &b)
    }

    /// Checks name, port, roles and shares.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.name.trim().is_empty() || self.name.chars().count() > 64 {
            return Err("The name is missing or longer than 64 characters".into());
        }
        if self.port == 0 {
            return Err("Port 0 is not allowed".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for s in &self.shares {
            if !valid_share_name(&s.name) {
                return Err(format!(
                    "Share name “{}”: letters, digits, - and _ only",
                    s.name
                ));
            }
            if !seen.insert(s.name.to_lowercase()) {
                return Err(format!("The share “{}” is listed twice", s.name));
            }
            if s.path.trim().is_empty() {
                return Err(format!("Share “{}”: path missing", s.name));
            }
        }
        Ok(())
    }

    pub fn share(&self, name: &str) -> Option<&Share> {
        self.shares
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// `share:<name>/<relative>` → path on this machine. `None` for an unknown share or a
    /// relative part with `..`.
    pub fn share_to_local(&self, s: &str) -> Option<PathBuf> {
        let rest = s.trim().strip_prefix(SHARE_PREFIX)?;
        let (name, rel) = rest.split_once(['/', '\\']).unwrap_or((rest, ""));
        let share = self.share(name)?;
        let mut p = PathBuf::from(share.path.trim());
        for part in rel.split(['/', '\\']).filter(|x| !x.is_empty()) {
            let comp = Path::new(part).components().next();
            if part == ".." || part == "." || !matches!(comp, Some(Component::Normal(_))) {
                return None;
            }
            p.push(part);
        }
        Some(p)
    }

    /// Local path → `share:<name>/<relative>` if it lies in a share (longest match).
    pub fn local_to_share(&self, p: &Path) -> Option<String> {
        self.local_to_share_with(p, cfg!(windows))
    }

    /// [`NetConfig::local_to_share`] with case folding on or off (on Windows on).
    fn local_to_share_with(&self, p: &Path, fold: bool) -> Option<String> {
        let original = p.to_string_lossy().trim().replace('\\', "/");
        self.shares
            .iter()
            .filter_map(|s| {
                let root = trim_slashes(s.path.trim().replace('\\', "/"));
                if root.is_empty() {
                    return None;
                }
                let rel_start = below_root(&original, &root, fold)?;
                // The relative part keeps the case of the original.
                let rel = original[rel_start..]
                    .trim_start_matches('/')
                    .trim_end_matches('/');
                Some((rel_start, format!("{SHARE_PREFIX}{}/{rel}", s.name)))
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, s)| s.trim_end_matches('/').to_string())
    }

    pub fn node(&self, id: &str) -> Option<&NodeEntry> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn peer_by_fingerprint(&self, fp: &str) -> Option<&PeerEntry> {
        self.peers
            .iter()
            .find(|p| p.fingerprint.eq_ignore_ascii_case(fp))
    }

    pub fn has_role(&self, r: Role) -> bool {
        self.roles.contains(&r)
    }
}

/// Writes atomically (temporary file, then rename); on Unix readable by the owner only.
/// One implementation for all settings files, see [`flown6_guard::files::write_private`].
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    Ok(flown6_guard::files::write_private(path, bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(shares: &[(&str, &str)]) -> NetConfig {
        NetConfig {
            shares: shares
                .iter()
                .map(|(n, p)| Share {
                    name: n.to_string(),
                    path: p.to_string(),
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn share_paths_map_both_ways() {
        let c = cfg(&[("faelle", "/mnt/faelle"), ("img", "/mnt/faelle/images")]);
        assert_eq!(
            c.share_to_local("share:faelle/X/fall.json"),
            Some(PathBuf::from("/mnt/faelle/X/fall.json"))
        );
        assert_eq!(
            c.share_to_local("share:FAELLE"),
            Some(PathBuf::from("/mnt/faelle"))
        );
        assert_eq!(c.share_to_local("share:faelle/../etc"), None);
        assert_eq!(c.share_to_local("share:nope/x"), None);
        assert_eq!(c.share_to_local("/mnt/faelle/x"), None);
        assert_eq!(
            c.local_to_share(Path::new("/mnt/faelle/X/fall.json"))
                .as_deref(),
            Some("share:faelle/X/fall.json")
        );
        // Longest match wins.
        assert_eq!(
            c.local_to_share(Path::new("/mnt/faelle/images/a.E01"))
                .as_deref(),
            Some("share:img/a.E01")
        );
        assert_eq!(
            c.local_to_share(Path::new("/mnt/faelle")).as_deref(),
            Some("share:faelle")
        );
        // Only at a boundary between folders.
        assert_eq!(c.local_to_share(Path::new("/mnt/faelleX/a")), None);
        assert_eq!(c.local_to_share(Path::new("/home/a")), None);
    }

    #[test]
    fn windows_style_share_roots() {
        let c = cfg(&[("faelle", "\\\\nas\\faelle\\")]);
        assert_eq!(
            c.local_to_share(Path::new("\\\\nas\\faelle\\Fall 1\\case.db"))
                .as_deref(),
            Some("share:faelle/Fall 1/case.db")
        );
    }

    #[test]
    fn case_folding_cuts_by_character_not_by_byte() {
        // `İ` (2 bytes) lowercases to `i̇` (3 bytes), `ẞ` (3 bytes) to `ß` (2 bytes): offsets of a
        // lowercased copy would cut the original at the wrong place.
        let c = cfg(&[("faelle", "D:/İmages/ẞtraße")]);
        assert_eq!(
            c.local_to_share_with(Path::new("d:\\i̇mages\\ßtraße\\Fall 1\\case.db"), true)
                .as_deref(),
            Some("share:faelle/Fall 1/case.db")
        );
        assert_eq!(
            c.local_to_share_with(Path::new("D:/İMAGES/ẞTRAßE/Ünter/x.db"), true)
                .as_deref(),
            Some("share:faelle/Ünter/x.db")
        );
        assert_eq!(
            c.local_to_share_with(Path::new("D:/İmages/ẞtraßeX/a"), true),
            None
        );
        // Without folding the case must match exactly.
        assert_eq!(
            c.local_to_share_with(Path::new("D:/İMAGES/ẞTRAßE/a"), false),
            None
        );
        assert_eq!(
            c.local_to_share_with(Path::new("D:/İmages/ẞtraße/a"), false)
                .as_deref(),
            Some("share:faelle/a")
        );
    }

    #[test]
    fn validation_and_roundtrip() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut c = cfg(&[("faelle", "/x")]);
        assert!(c.validate().is_ok());
        c.save(dir.path()).expect("save");
        assert_eq!(NetConfig::load(dir.path()), c);
        c.shares.push(Share {
            name: "FAELLE".into(),
            path: "/y".into(),
        });
        assert!(c.validate().is_err());
        c.shares.pop();
        c.shares.push(Share {
            name: "a b".into(),
            path: "/y".into(),
        });
        assert!(c.validate().is_err());
        // If the file is missing, the default applies: off.
        assert!(!NetConfig::load(&dir.path().join("nichts")).enabled);
    }

    /// New settings decide the processing slots by the machine; a file that already holds a
    /// number (the old default 1, or one chosen by hand) keeps it.
    #[test]
    fn process_slots_default_to_automatic_and_old_files_keep_their_number() {
        assert_eq!(NetConfig::default().process_slots, AUTO_SLOTS);
        let dir = tempfile::tempdir().expect("tmp");
        let old = |slots: &str| {
            format!(
                "{{ \"format\": \"flown6-net/1\", \"enabled\": true, \"name\": \"n\", \"serve\": true, \"port\": 7346{slots} }}"
            )
        };
        std::fs::write(config_path(dir.path()), old(", \"processSlots\": 1")).expect("write");
        let c = NetConfig::load_strict(dir.path()).expect("load");
        assert_eq!(c.process_slots, 1);
        c.save(dir.path()).expect("save");
        assert_eq!(
            NetConfig::load(dir.path()).process_slots,
            1,
            "stays explicit"
        );
        std::fs::write(config_path(dir.path()), old(", \"processSlots\": 6")).expect("write");
        assert_eq!(NetConfig::load(dir.path()).process_slots, 6);
        std::fs::write(config_path(dir.path()), old("")).expect("write");
        assert_eq!(NetConfig::load(dir.path()).process_slots, AUTO_SLOTS);
        let mut c = NetConfig::default();
        c.save(dir.path()).expect("save");
        let text = std::fs::read_to_string(config_path(dir.path())).expect("read");
        assert!(text.contains("\"processSlots\": 0"), "{text}");
        assert_eq!(NetConfig::load(dir.path()).process_slots, AUTO_SLOTS);
        c.process_slots = 3;
        c.save(dir.path()).expect("save");
        assert_eq!(NetConfig::load(dir.path()).process_slots, 3);
        assert_eq!(clamp_slots(0), AUTO_SLOTS);
        assert_eq!(clamp_slots(40), MAX_SLOTS);
    }

    /// A damaged `net.json` is an error, not a default: otherwise whoever saves afterwards would
    /// overwrite all pairings.
    #[test]
    fn strict_load_tells_missing_from_damaged() {
        let dir = tempfile::tempdir().expect("tmp");
        assert!(
            NetConfig::load_strict(dir.path()).is_ok_and(|c| !c.enabled),
            "missing file = default"
        );
        std::fs::write(config_path(dir.path()), b"{ \"format\": \"flown6-net/1\", ")
            .expect("write");
        assert!(NetConfig::load_strict(dir.path()).is_err());
        std::fs::write(config_path(dir.path()), b"{ \"format\": \"flown6-net/9\" }")
            .expect("write");
        assert!(NetConfig::load_strict(dir.path()).is_err());
        // `load` stays lenient (display only).
        assert!(!NetConfig::load(dir.path()).enabled);
    }
}
