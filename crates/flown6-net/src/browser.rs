//! `<config>/net/browser.json`: browser access to the cases of a case node (ADR 0079).
//!
//! A case node can serve its cases to browsers in the LAN. People sign in with their directory
//! account (LDAP or Active Directory, [`crate::ldap`]) or as the local administrator of this
//! node, who exists for the day the directory is not reachable. Who may open which case is
//! decided here, per case, by user or group.
//!
//! The file holds a password of a directory account and the hash of the administrator's
//! password; it is written like the identity (owner only) and never leaves the machine: the
//! settings API hands out [`BrowserConfig::redacted`].

use crate::config::write_private;
use crate::{NetError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FORMAT: &str = "flown6-browser/1";
/// Default port for browsers.
pub const DEFAULT_PORT: u16 = 7347;

const PBKDF2_ROUNDS: u32 = 600_000;
const HASH_SCHEME: &str = "pbkdf2-sha256";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LdapConfig {
    /// `ldaps://host[:636]` or `ldap://host[:389]` (then with StartTLS).
    #[serde(default)]
    pub url: String,
    /// Upgrade an `ldap://` connection with StartTLS. Without TLS nobody is signed in: the
    /// password would cross the network in the clear.
    #[serde(default = "yes")]
    pub start_tls: bool,
    /// PEM file with the certificate authority of the directory server; empty: the
    /// certificate authorities of the system.
    #[serde(default)]
    pub ca_file: String,
    /// Sign-in name sent to the directory, with `{user}` for what the person typed. Active
    /// Directory: `{user}@example.org`. Empty: the entry is searched with the service account
    /// ([`LdapConfig::bind_dn`]) and its DN is used.
    #[serde(default)]
    pub user_bind: String,
    /// Service account for searching: needed without [`LdapConfig::user_bind`]; with it, used
    /// only to look signed-in people up again (account gone or disabled, groups changed; ADR 0079
    /// addendum 2026-11-27). Without a service account those changes reach a signed-in person
    /// only when the session ends.
    #[serde(default)]
    pub bind_dn: String,
    #[serde(default)]
    pub bind_password: String,
    /// Where people and groups are searched.
    #[serde(default)]
    pub base_dn: String,
    /// Filter for the entry of a person, with `{user}`. Active Directory:
    /// `(sAMAccountName={user})`, otherwise typically `(uid={user})`.
    #[serde(default = "default_user_filter")]
    pub user_filter: String,
    /// Filter for the groups of a person, with `{dn}` and `{user}`; e.g. `(member={dn})` or
    /// `(memberUid={user})`. Empty: only the attribute `memberOf` of the entry.
    #[serde(default)]
    pub group_filter: String,
    /// Active Directory: also groups reached through other groups.
    #[serde(default)]
    pub nested_groups: bool,
}

fn yes() -> bool {
    true
}

fn default_user_filter() -> String {
    "(sAMAccountName={user})".into()
}

/// Local administrator of this node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LocalAdmin {
    pub name: String,
    /// `pbkdf2-sha256$<rounds>$<salt hex>$<hash hex>`.
    pub hash: String,
}

/// Who may open a case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    /// Case file or case folder on this machine.
    pub case: String,
    /// May work on the case: `user:<sign-in name>` and `group:<name or DN>`.
    #[serde(default)]
    pub principals: Vec<String>,
    /// May only view the case (no tags, comments, reports).
    #[serde(default)]
    pub readers: Vec<String>,
}

/// What a person may do with a case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    None,
    /// View only.
    Read,
    /// View, tag, comment, report.
    Work,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserConfig {
    pub format: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Certificate chain and key (PEM) for browsers. Empty: the self-signed certificate of this
    /// node, which browsers show a warning for.
    #[serde(default)]
    pub cert_file: String,
    #[serde(default)]
    pub key_file: String,
    #[serde(default)]
    pub ldap: Option<LdapConfig>,
    #[serde(default)]
    pub admin: Option<LocalAdmin>,
    /// Principals that may open every case of this node.
    #[serde(default)]
    pub admins: Vec<String>,
    #[serde(default)]
    pub grants: Vec<Grant>,
    /// A session ends this many hours after signing in.
    #[serde(default = "default_hours")]
    pub session_hours: u32,
    /// Memory for the caches of all open cases together, in MiB; absent or 0: from the machine's
    /// memory. Read when the node starts.
    #[serde(
        rename = "memoryBudgetMiB",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub memory_budget_mib: Option<u64>,
    /// Cases held open at the same time; absent or 0: from the memory budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_open_cases: Option<usize>,
    /// Threads of one vector search; absent or 0: from the cores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_search_threads: Option<usize>,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn default_hours() -> u32 {
    12
}

impl Default for BrowserConfig {
    fn default() -> Self {
        BrowserConfig {
            format: FORMAT.into(),
            enabled: false,
            port: DEFAULT_PORT,
            cert_file: String::new(),
            key_file: String::new(),
            ldap: None,
            admin: None,
            admins: vec![],
            grants: vec![],
            session_hours: default_hours(),
            memory_budget_mib: None,
            max_open_cases: None,
            vector_search_threads: None,
        }
    }
}

pub fn config_path(net_dir: &Path) -> PathBuf {
    net_dir.join("browser.json")
}

/// A person who signed in, as the directory describes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    /// Sign-in name, lower case; author of tags and comments.
    pub login: String,
    /// Display name.
    pub name: String,
    pub dn: String,
    /// DNs of the groups.
    pub groups: Vec<String>,
}

/// Sign-in name as it is compared and recorded: trimmed, lower case, without a domain
/// (`DOMAIN\name`, `name@domain`).
pub fn normalize_login(s: &str) -> String {
    let s = s.trim();
    let s = s.rsplit_once('\\').map(|(_, n)| n).unwrap_or(s);
    let s = s.split_once('@').map(|(n, _)| n).unwrap_or(s);
    s.to_lowercase()
}

/// Value of the first component of a DN (`CN=Team A,OU=…` → `Team A`).
fn first_rdn_value(dn: &str) -> &str {
    let first = dn.split(',').next().unwrap_or(dn);
    first
        .split_once('=')
        .map(|(_, v)| v)
        .unwrap_or(first)
        .trim()
}

/// Does the principal (`user:…`, `group:…`) name this person?
pub fn principal_matches(principal: &str, p: &Person) -> bool {
    let principal = principal.trim();
    if let Some(u) = principal.strip_prefix("user:") {
        return normalize_login(u) == p.login;
    }
    if let Some(g) = principal.strip_prefix("group:") {
        let g = g.trim();
        return !g.is_empty()
            && p.groups.iter().any(|dn| {
                dn.trim().eq_ignore_ascii_case(g)
                    || dn.trim().to_lowercase() == g.to_lowercase()
                    || first_rdn_value(dn).to_lowercase() == g.to_lowercase()
            });
    }
    false
}

fn valid_principal(p: &str) -> bool {
    let p = p.trim();
    p.len() <= 512
        && (p
            .strip_prefix("user:")
            .is_some_and(|u| !u.trim().is_empty())
            || p.strip_prefix("group:")
                .is_some_and(|g| !g.trim().is_empty()))
}

impl BrowserConfig {
    pub fn load(net_dir: &Path) -> BrowserConfig {
        BrowserConfig::load_strict(net_dir).unwrap_or_default()
    }

    /// Like [`BrowserConfig::load`], but a file that cannot be read is an error and not the
    /// default: whoever writes back must not replace the settings with an empty set.
    pub fn load_strict(net_dir: &Path) -> Result<BrowserConfig> {
        let path = config_path(net_dir);
        let b = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BrowserConfig::default());
            }
            Err(e) => {
                return Err(NetError::Other(format!(
                    "{} not readable: {e}",
                    path.display()
                )));
            }
        };
        let c: BrowserConfig = serde_json::from_slice(&b)
            .map_err(|e| NetError::Other(format!("{} is damaged: {e}", path.display())))?;
        if c.format != FORMAT {
            return Err(NetError::Other(format!(
                "{}: unknown format “{}”",
                path.display(),
                c.format
            )));
        }
        Ok(c)
    }

    pub fn save(&self, net_dir: &Path) -> Result<()> {
        let b = serde_json::to_vec_pretty(self).map_err(|e| NetError::Other(e.to_string()))?;
        write_private(&config_path(net_dir), &b)
    }

    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.port == 0 {
            return Err("Port 0 is not allowed".into());
        }
        if self.cert_file.trim().is_empty() != self.key_file.trim().is_empty() {
            return Err("Certificate and key belong together: give both files or none".into());
        }
        if !(1..=24 * 30).contains(&self.session_hours) {
            return Err("A session lasts between 1 hour and 30 days".into());
        }
        if let Some(l) = &self.ldap {
            let url = l.url.trim();
            if !(url.starts_with("ldaps://") || url.starts_with("ldap://")) {
                return Err("Directory server: address must start with ldaps:// or ldap://".into());
            }
            if url.starts_with("ldap://") && !l.start_tls {
                return Err(
                    "Directory server: ldap:// only with StartTLS, otherwise passwords cross the network unprotected"
                        .into(),
                );
            }
            if l.base_dn.trim().is_empty() {
                return Err("Directory server: search base missing".into());
            }
            if !l.user_filter.contains("{user}") {
                return Err("Directory server: the filter for people needs {user}".into());
            }
            if l.user_bind.trim().is_empty() && l.bind_dn.trim().is_empty() {
                return Err(
                    "Directory server: give the sign-in name pattern or a service account".into(),
                );
            }
            if !l.user_bind.trim().is_empty() && !l.user_bind.contains("{user}") {
                return Err("Directory server: the sign-in name pattern needs {user}".into());
            }
        }
        if let Some(a) = &self.admin
            && (normalize_login(&a.name).is_empty() || a.hash.is_empty())
        {
            return Err("Local administrator: name or password missing".into());
        }
        for p in self.admins.iter().chain(
            self.grants
                .iter()
                .flat_map(|g| g.principals.iter().chain(g.readers.iter())),
        ) {
            if !valid_principal(p) {
                return Err(format!(
                    "“{p}”: expected user:<sign-in name> or group:<name>"
                ));
            }
        }
        if self.grants.iter().any(|g| g.case.trim().is_empty()) {
            return Err("A case without a path is listed".into());
        }
        if self.enabled && self.ldap.is_none() && self.admin.is_none() {
            return Err(
                "Nobody could sign in: set up the directory server or the local administrator"
                    .into(),
            );
        }
        Ok(())
    }

    /// The settings without secrets, for the settings page.
    pub fn redacted(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(l) = v.get_mut("ldap").and_then(|l| l.as_object_mut()) {
            let has = l
                .get("bindPassword")
                .and_then(|p| p.as_str())
                .is_some_and(|p| !p.is_empty());
            l.remove("bindPassword");
            l.insert("hasBindPassword".into(), has.into());
        }
        if let Some(a) = v.get_mut("admin").and_then(|a| a.as_object_mut()) {
            a.remove("hash");
        }
        v
    }

    /// Is this the local administrator with the right password? Constant effort whether the
    /// name matches or not.
    pub fn check_admin(&self, name: &str, password: &str) -> bool {
        let (expected_name, hash) = match &self.admin {
            Some(a) => (normalize_login(&a.name), a.hash.as_str()),
            None => (String::new(), ""),
        };
        let ok = verify_password(hash, password);
        ok && !expected_name.is_empty() && normalize_login(name) == expected_name
    }

    pub fn is_admin(&self, p: &Person) -> bool {
        self.admins.iter().any(|a| principal_matches(a, p))
    }

    /// What the person may do with the case (compared by path text as stored in the grants).
    /// Whoever is named for working and for viewing may work.
    pub fn access(&self, p: &Person, case: &str) -> Access {
        if self.is_admin(p) {
            return Access::Work;
        }
        let named = |list: &[String]| list.iter().any(|x| principal_matches(x, p));
        self.grants
            .iter()
            .filter(|g| g.case == case)
            .map(|g| {
                if named(&g.principals) {
                    Access::Work
                } else if named(&g.readers) {
                    Access::Read
                } else {
                    Access::None
                }
            })
            .max()
            .unwrap_or(Access::None)
    }

    pub fn may_open(&self, p: &Person, case: &str) -> bool {
        self.access(p, case) != Access::None
    }
}

/// Hash for [`LocalAdmin::hash`].
pub fn hash_password(password: &str) -> String {
    let salt = crate::random_bytes::<16>();
    let mut out = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(PBKDF2_ROUNDS).unwrap_or(std::num::NonZeroU32::MIN),
        &salt,
        password.as_bytes(),
        &mut out,
    );
    format!(
        "{HASH_SCHEME}${PBKDF2_ROUNDS}${}${}",
        crate::hex(&salt),
        crate::hex(&out)
    )
}

/// Compares in constant time. An unreadable hash still costs one derivation, so the answer
/// time does not tell whether an administrator is set up.
pub fn verify_password(hash: &str, password: &str) -> bool {
    let mut parts = hash.split('$');
    let parsed = (|| {
        if parts.next()? != HASH_SCHEME {
            return None;
        }
        let rounds = std::num::NonZeroU32::new(parts.next()?.parse().ok()?)?;
        let salt = crate::unhex(parts.next()?)?;
        let want = crate::unhex(parts.next()?)?;
        Some((rounds, salt, want))
    })();
    match parsed {
        Some((rounds, salt, want)) if rounds.get() <= 10_000_000 => ring::pbkdf2::verify(
            ring::pbkdf2::PBKDF2_HMAC_SHA256,
            rounds,
            &salt,
            password.as_bytes(),
            &want,
        )
        .is_ok(),
        _ => {
            let mut sink = [0u8; 32];
            ring::pbkdf2::derive(
                ring::pbkdf2::PBKDF2_HMAC_SHA256,
                std::num::NonZeroU32::new(PBKDF2_ROUNDS).unwrap_or(std::num::NonZeroU32::MIN),
                b"no-administrator",
                password.as_bytes(),
                &mut sink,
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person() -> Person {
        Person {
            login: "alice".into(),
            name: "Alice A.".into(),
            dn: "CN=Alice A.,OU=People,DC=example,DC=org".into(),
            groups: vec![
                "CN=Forensics,OU=Groups,DC=example,DC=org".into(),
                "cn=case-17,ou=groups,dc=example,dc=org".into(),
            ],
        }
    }

    #[test]
    fn sign_in_names_are_compared_without_domain_and_case() {
        assert_eq!(normalize_login(" EXAMPLE\\Alice "), "alice");
        assert_eq!(normalize_login("Alice@example.org"), "alice");
        assert_eq!(normalize_login("alice"), "alice");
    }

    #[test]
    fn principals_name_users_and_groups() {
        let p = person();
        assert!(principal_matches("user:Alice", &p));
        assert!(principal_matches("user:alice@example.org", &p));
        assert!(!principal_matches("user:bob", &p));
        assert!(principal_matches("group:forensics", &p));
        assert!(principal_matches(
            "group:CN=Case-17,OU=Groups,DC=example,DC=org",
            &p
        ));
        assert!(!principal_matches("group:Groups", &p));
        assert!(!principal_matches("group:", &p));
        assert!(!principal_matches("alice", &p));
    }

    #[test]
    fn cases_open_by_grant_or_for_administrators() {
        let p = person();
        let mut c = BrowserConfig {
            grants: vec![
                Grant {
                    case: "/cases/a".into(),
                    principals: vec!["group:case-17".into()],
                    readers: vec![],
                },
                Grant {
                    case: "/cases/b".into(),
                    principals: vec!["user:bob".into()],
                    readers: vec!["user:alice".into()],
                },
            ],
            ..Default::default()
        };
        assert_eq!(c.access(&p, "/cases/a"), Access::Work);
        assert_eq!(c.access(&p, "/cases/b"), Access::Read, "may only view");
        assert!(!c.may_open(&p, "/cases/c"));
        c.admins = vec!["group:Forensics".into()];
        assert_eq!(c.access(&p, "/cases/b"), Access::Work);
        assert!(c.may_open(&p, "/cases/c"));
    }

    #[test]
    fn administrator_password() {
        let hash = hash_password("correct horse");
        assert!(verify_password(&hash, "correct horse"));
        assert!(!verify_password(&hash, "wrong"));
        assert!(!verify_password("", "correct horse"));
        assert!(!verify_password("pbkdf2-sha256$0$00$00", "x"));
        let c = BrowserConfig {
            admin: Some(LocalAdmin {
                name: "Admin".into(),
                hash,
            }),
            ..Default::default()
        };
        assert!(c.check_admin("admin", "correct horse"));
        assert!(!c.check_admin("other", "correct horse"));
        assert!(!c.check_admin("admin", ""));
        assert!(!BrowserConfig::default().check_admin("", ""));
    }

    #[test]
    fn settings_are_checked_and_secrets_stay_here() {
        let mut c = BrowserConfig {
            enabled: true,
            ..Default::default()
        };
        assert!(c.validate().is_err(), "nobody could sign in");
        c.ldap = Some(LdapConfig {
            url: "ldap://dc.example.org".into(),
            start_tls: false,
            base_dn: "DC=example,DC=org".into(),
            user_bind: "{user}@example.org".into(),
            user_filter: default_user_filter(),
            bind_password: "secret".into(),
            ..Default::default()
        });
        assert!(c.validate().is_err(), "no TLS");
        if let Some(l) = c.ldap.as_mut() {
            l.start_tls = true;
        }
        c.validate().expect("valid");
        c.admins = vec!["forensics".into()];
        assert!(c.validate().is_err(), "principal without kind");
        c.admins = vec!["group:forensics".into()];
        c.admin = Some(LocalAdmin {
            name: "admin".into(),
            hash: hash_password("x"),
        });
        let r = c.redacted().to_string();
        assert!(!r.contains("secret") && !r.contains("pbkdf2"), "{r}");
        assert!(r.contains("hasBindPassword"));

        let dir = tempfile::tempdir().expect("tmp");
        c.save(dir.path()).expect("save");
        assert_eq!(BrowserConfig::load_strict(dir.path()).expect("load"), c);
    }
}
