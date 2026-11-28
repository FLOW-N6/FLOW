//! Sign-in against LDAP or Active Directory (ADR 0079).
//!
//! The directory checks the password: this side binds as the person and never stores what was
//! typed. Two ways lead to the bind name:
//! - a pattern ([`LdapConfig::user_bind`], Active Directory: `{user}@example.org`), or
//! - a search for the entry with a service account, then a bind with the entry's DN.
//!
//! After the bind the entry is read for the display name and the groups (`memberOf`, an own
//! group filter, and for Active Directory groups reached through other groups).
//!
//! A person who is signed in is looked up again from time to time with the service account
//! ([`lookup`]): an account that was removed or disabled, or that lost a group, does not keep its
//! browser session until it expires (ADR 0079 addendum 2026-11-27).
//!
//! Only over TLS (`ldaps://` or StartTLS); the server certificate is checked against the
//! system's certificate authorities or the configured one.

use crate::browser::{LdapConfig, Person, normalize_login};
use ldap3::{Ldap, LdapConnAsync, LdapConnSettings, Scope, SearchEntry, dn_escape, ldap_escape};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use std::sync::Arc;
use std::time::Duration;

const CONNECT: Duration = Duration::from_secs(8);
const OPERATION: Duration = Duration::from_secs(15);
/// Active Directory: matching rule "in chain" (groups reached through other groups).
const IN_CHAIN: &str = "1.2.840.113556.1.4.1941";
/// Active Directory `userAccountControl`: the account is disabled.
const ACCOUNT_DISABLED: u64 = 0x2;
/// Attributes read from the entry of a person.
const PERSON_ATTRS: [&str; 4] = ["cn", "displayName", "memberOf", "userAccountControl"];
/// LDAP result codes.
const INVALID_CREDENTIALS: u32 = 49;
const SIZE_LIMIT: u32 = 4;
const REFERRAL: u32 = 10;

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Unknown person or wrong password; deliberately not told apart.
    #[error("Sign-in name or password is wrong")]
    Rejected,
    /// The directory could not answer (connection, TLS, settings).
    #[error("Directory server: {0}")]
    Unavailable(String),
}

fn unavailable(e: impl ToString) -> AuthError {
    AuthError::Unavailable(e.to_string())
}

/// TLS towards the directory server: the system's certificate authorities plus the configured
/// file.
fn tls(cfg: &LdapConfig) -> Result<Arc<rustls::ClientConfig>, AuthError> {
    // The system's store is read once per process: it is hundreds of certificates read from
    // disk (or the Windows store), and in the morning a whole department signs in at once.
    static NATIVE: std::sync::OnceLock<Vec<CertificateDer<'static>>> = std::sync::OnceLock::new();
    let native = NATIVE.get_or_init(|| rustls_native_certs::load_native_certs().certs);
    let mut roots = rustls::RootCertStore::empty();
    for c in native {
        let _ = roots.add(c.clone());
    }
    let ca = cfg.ca_file.trim();
    if !ca.is_empty() {
        let certs = CertificateDer::pem_file_iter(ca)
            .map_err(|e| unavailable(format!("certificate authority {ca}: {e}")))?;
        let mut n = 0;
        for c in certs {
            let c = c.map_err(|e| unavailable(format!("certificate authority {ca}: {e}")))?;
            roots
                .add(c)
                .map_err(|e| unavailable(format!("certificate authority {ca}: {e}")))?;
            n += 1;
        }
        if n == 0 {
            return Err(unavailable(format!(
                "certificate authority {ca}: no certificate in the file"
            )));
        }
    }
    let c = rustls::ClientConfig::builder_with_provider(crate::tls::provider())
        .with_safe_default_protocol_versions()
        .map_err(unavailable)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(c))
}

async fn connect(cfg: &LdapConfig) -> Result<Ldap, AuthError> {
    let url = cfg.url.trim();
    let plain = url.starts_with("ldap://");
    if !(plain || url.starts_with("ldaps://")) || (plain && !cfg.start_tls) {
        return Err(unavailable("only ldaps:// or ldap:// with StartTLS"));
    }
    let settings = LdapConnSettings::new()
        .set_conn_timeout(CONNECT)
        .set_config(tls(cfg)?)
        .set_starttls(plain);
    let (conn, mut ldap) = LdapConnAsync::with_settings(settings, url)
        .await
        .map_err(unavailable)?;
    ldap3::drive!(conn);
    ldap.with_timeout(OPERATION);
    Ok(ldap)
}

/// `Ok(false)`: the directory refused name or password.
async fn bind(ldap: &mut Ldap, dn: &str, password: &str) -> Result<bool, AuthError> {
    let r = ldap
        .with_timeout(OPERATION)
        .simple_bind(dn, password)
        .await
        .map_err(unavailable)?;
    match r.rc {
        0 => Ok(true),
        INVALID_CREDENTIALS => Ok(false),
        _ => Err(unavailable(format!("bind refused ({}): {}", r.rc, r.text))),
    }
}

async fn search(
    ldap: &mut Ldap,
    base: &str,
    filter: &str,
    attrs: &[&str],
) -> Result<Vec<SearchEntry>, AuthError> {
    let r = ldap
        .with_timeout(OPERATION)
        .search(base, Scope::Subtree, filter, attrs)
        .await
        .map_err(unavailable)?;
    let (entries, res) = (r.0, r.1);
    if !matches!(res.rc, 0 | SIZE_LIMIT | REFERRAL) {
        return Err(unavailable(format!(
            "search {filter} failed ({}): {}",
            res.rc, res.text
        )));
    }
    Ok(entries
        .into_iter()
        .filter(|e| !e.is_ref() && !e.is_intermediate())
        .map(SearchEntry::construct)
        .collect())
}

/// Bind name from the pattern ([`LdapConfig::user_bind`]). A pattern that is a DN
/// (`uid={user},ou=people,…`) gets the name escaped as an attribute value (RFC 4514), so
/// `alice,ou=other` cannot move the bind to another entry; a user principal name pattern
/// (`{user}@example.org`) takes the name as it is.
pub fn fill_bind(pattern: &str, user: &str) -> String {
    if pattern.contains('=') {
        pattern.replace("{user}", &dn_escape(user))
    } else {
        pattern.replace("{user}", user)
    }
}

/// Filter with the placeholders filled in; the values are escaped, so what a person types can
/// never change the filter.
pub fn fill_filter(pattern: &str, user: &str, dn: &str) -> String {
    pattern
        .replace("{user}", &ldap_escape(user))
        .replace("{dn}", &ldap_escape(dn))
}

fn first<'a>(e: &'a SearchEntry, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|n| {
        e.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .and_then(|(_, v)| v.first())
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
    })
}

/// Checks name and password with the directory and reads who the person is.
pub async fn authenticate(
    cfg: &LdapConfig,
    user: &str,
    password: &str,
) -> Result<Person, AuthError> {
    let user = user.trim();
    // An empty password would be an "unauthenticated bind", which directories accept.
    if user.is_empty() || password.is_empty() || user.len() > 256 || password.len() > 1024 {
        return Err(AuthError::Rejected);
    }
    let login = normalize_login(user);
    // `DOMAIN\` or `@domain` alone leave no name; control characters are no part of one.
    if login.is_empty() || login.chars().any(char::is_control) {
        return Err(AuthError::Rejected);
    }
    let base = cfg.base_dn.trim();
    let user_filter = fill_filter(&cfg.user_filter, &login, "");
    let attrs = PERSON_ATTRS;
    let mut ldap = connect(cfg).await?;

    let entry = if cfg.user_bind.trim().is_empty() {
        // Find the entry as the service account, then bind as the entry.
        if !bind(&mut ldap, cfg.bind_dn.trim(), &cfg.bind_password).await? {
            return Err(unavailable("the service account was refused"));
        }
        let mut found = search(&mut ldap, base, &user_filter, &attrs).await?;
        if found.len() != 1 {
            let _ = ldap.unbind().await;
            return Err(AuthError::Rejected);
        }
        let entry = found.remove(0);
        let mut as_user = connect(cfg).await?;
        let ok = bind(&mut as_user, &entry.dn, password).await?;
        let _ = as_user.unbind().await;
        if !ok {
            let _ = ldap.unbind().await;
            return Err(AuthError::Rejected);
        }
        entry
    } else {
        let name = fill_bind(&cfg.user_bind, &login);
        if !bind(&mut ldap, &name, password).await? {
            return Err(AuthError::Rejected);
        }
        let mut found = search(&mut ldap, base, &user_filter, &attrs).await?;
        if found.len() != 1 {
            let _ = ldap.unbind().await;
            return Err(unavailable(format!(
                "signed in, but the filter {user_filter} finds {} entries under {base}",
                found.len()
            )));
        }
        found.remove(0)
    };

    let person = person_of(&mut ldap, cfg, &login, entry).await;
    let _ = ldap.unbind().await;
    person
}

/// Display name and groups of an entry: `memberOf`, the own group filter and, for Active
/// Directory, groups reached through other groups.
async fn person_of(
    ldap: &mut Ldap,
    cfg: &LdapConfig,
    login: &str,
    entry: SearchEntry,
) -> Result<Person, AuthError> {
    let base = cfg.base_dn.trim();
    let mut groups: Vec<String> = entry
        .attrs
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("memberOf"))
        .flat_map(|(_, v)| v.iter().cloned())
        .collect();
    let mut extra = vec![];
    if !cfg.group_filter.trim().is_empty() {
        extra.push(fill_filter(&cfg.group_filter, login, &entry.dn));
    }
    if cfg.nested_groups {
        extra.push(format!(
            "(member:{IN_CHAIN}:={})",
            ldap_escape(entry.dn.as_str())
        ));
    }
    for f in extra {
        for g in search(ldap, base, &f, &["cn"]).await? {
            groups.push(g.dn);
        }
    }
    groups.sort_by_key(|g| g.to_lowercase());
    groups.dedup_by_key(|g| g.to_lowercase());

    Ok(Person {
        name: first(&entry, &["displayName", "cn"])
            .unwrap_or(login)
            .to_string(),
        login: login.to_string(),
        dn: entry.dn,
        groups,
    })
}

/// Can signed-in people be looked up again? Only with a service account: the password of the
/// person is never kept, so without one the directory cannot be asked after the sign-in.
pub fn can_recheck(cfg: &LdapConfig) -> bool {
    !cfg.bind_dn.trim().is_empty()
}

/// Is the account disabled (Active Directory `userAccountControl`)?
fn disabled(e: &SearchEntry) -> bool {
    first(e, &["userAccountControl"])
        .and_then(|v| v.trim().parse::<u64>().ok())
        .is_some_and(|v| v & ACCOUNT_DISABLED != 0)
}

/// Looks a signed-in person up again with the service account: who they are now and their
/// groups. `Ok(None)`: the account is gone (the filter finds no entry) or disabled. Errors: the
/// directory cannot answer, there is no service account, or the filter finds several entries.
pub async fn lookup(cfg: &LdapConfig, login: &str) -> Result<Option<Person>, AuthError> {
    if !can_recheck(cfg) {
        return Err(unavailable("no service account to look people up"));
    }
    let login = normalize_login(login);
    if login.is_empty() || login.chars().any(char::is_control) {
        return Ok(None);
    }
    let base = cfg.base_dn.trim();
    let filter = fill_filter(&cfg.user_filter, &login, "");
    let mut ldap = connect(cfg).await?;
    if !bind(&mut ldap, cfg.bind_dn.trim(), &cfg.bind_password).await? {
        return Err(unavailable("the service account was refused"));
    }
    let mut found = search(&mut ldap, base, &filter, &PERSON_ATTRS).await?;
    let r = match found.len() {
        0 => Ok(None),
        1 => {
            let entry = found.remove(0);
            if disabled(&entry) {
                Ok(None)
            } else {
                person_of(&mut ldap, cfg, &login, entry).await.map(Some)
            }
        }
        n => Err(unavailable(format!(
            "the filter {filter} finds {n} entries under {base}"
        ))),
    };
    let _ = ldap.unbind().await;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_names_cannot_change_the_filter() {
        assert_eq!(
            fill_filter("(sAMAccountName={user})", "a*)(uid=*", ""),
            "(sAMAccountName=a\\2a\\29\\28uid=\\2a)"
        );
        assert_eq!(
            fill_filter("(member={dn})", "", "CN=A (ext),DC=x"),
            "(member=CN=A \\28ext\\29,DC=x)"
        );
    }

    #[test]
    fn typed_names_cannot_change_the_bind_dn() {
        assert_eq!(
            fill_bind("uid={user},ou=people,dc=x", "alice,ou=admins"),
            "uid=alice\\2cou\\3dadmins,ou=people,dc=x"
        );
        assert_eq!(
            fill_bind("{user}@example.org", "alice"),
            "alice@example.org"
        );
        assert_eq!(fill_bind("EXAMPLE\\{user}", "alice"), "EXAMPLE\\alice");
    }

    #[tokio::test]
    async fn empty_passwords_and_unprotected_connections_are_refused() {
        let cfg = LdapConfig {
            url: "ldap://127.0.0.1:1".into(),
            start_tls: false,
            base_dn: "dc=x".into(),
            user_bind: "{user}".into(),
            user_filter: "(uid={user})".into(),
            ..Default::default()
        };
        assert!(matches!(
            authenticate(&cfg, "alice", "").await,
            Err(AuthError::Rejected)
        ));
        for user in ["EXAMPLE\\", "@example.org", "al\0ice"] {
            assert!(matches!(
                authenticate(&cfg, user, "pw").await,
                Err(AuthError::Rejected)
            ));
        }
        assert!(matches!(
            authenticate(&cfg, "alice", "pw").await,
            Err(AuthError::Unavailable(_))
        ));
    }

    /// Looking up again needs the service account; a disabled Active Directory account counts as
    /// gone.
    #[tokio::test]
    async fn looking_up_again_needs_a_service_account() {
        let direct = LdapConfig {
            url: "ldaps://127.0.0.1:1".into(),
            base_dn: "dc=x".into(),
            user_bind: "{user}@example.org".into(),
            user_filter: "(sAMAccountName={user})".into(),
            ..Default::default()
        };
        assert!(!can_recheck(&direct));
        assert!(matches!(
            lookup(&direct, "alice").await,
            Err(AuthError::Unavailable(_))
        ));
        let service = LdapConfig {
            bind_dn: "CN=svc,DC=x".into(),
            bind_password: "pw".into(),
            ..direct
        };
        assert!(can_recheck(&service));
        // Unreachable: an error, never "gone" (that would sign everyone out).
        assert!(matches!(
            lookup(&service, "alice").await,
            Err(AuthError::Unavailable(_))
        ));

        let entry = |uac: Option<&str>| SearchEntry {
            dn: "CN=a,DC=x".into(),
            attrs: uac
                .map(|v| [("userAccountControl".to_string(), vec![v.to_string()])].into())
                .unwrap_or_default(),
            bin_attrs: Default::default(),
        };
        assert!(!disabled(&entry(None)));
        assert!(!disabled(&entry(Some("512"))));
        assert!(disabled(&entry(Some("514"))));
        assert!(disabled(&entry(Some("66050"))));
        assert!(!disabled(&entry(Some("x"))));
    }
}
