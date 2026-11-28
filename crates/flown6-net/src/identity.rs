//! Identity of a machine: self-signed certificate (ECDSA P-256) and key in
//! `<config>/net/identity.json`. A machine is recognised by the SHA-256 fingerprint of its certificate.

use crate::{NetError, Result, hex, unhex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of(der: &[u8]) -> Fingerprint {
        Fingerprint(Sha256::digest(der).into())
    }

    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    pub fn parse(s: &str) -> Option<Fingerprint> {
        let clean: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        let b = unhex(&clean)?;
        Some(Fingerprint(b.try_into().ok()?))
    }

    /// Identifier of a machine: the first 16 hex characters of the fingerprint.
    pub fn id(&self) -> String {
        hex(&self.0[..8])
    }

    /// For comparing on screen: `AB12 CD34 EF56 7890`.
    pub fn short(&self) -> String {
        let h = hex(&self.0[..8]).to_uppercase();
        h.as_bytes()
            .chunks(4)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl std::fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fingerprint({})", self.id())
    }
}

pub struct Identity {
    pub cert_der: Vec<u8>,
    /// PKCS#8.
    pub key_der: Vec<u8>,
    pub fingerprint: Fingerprint,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Identity({:?})", self.fingerprint)
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    format: String,
    cert: String,
    key: String,
}

const FORMAT: &str = "flown6-identity/1";

pub fn identity_path(net_dir: &Path) -> PathBuf {
    net_dir.join("identity.json")
}

impl Identity {
    /// New certificate (in memory only).
    pub fn generate() -> Result<Identity> {
        let key = rcgen::KeyPair::generate().map_err(|e| NetError::Tls(e.to_string()))?;
        let mut params = rcgen::CertificateParams::new(vec!["flown6-node".to_string()])
            .map_err(|e| NetError::Tls(e.to_string()))?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "FLOW node");
        let cert = params
            .self_signed(&key)
            .map_err(|e| NetError::Tls(e.to_string()))?;
        let cert_der = cert.der().to_vec();
        Ok(Identity {
            fingerprint: Fingerprint::of(&cert_der),
            cert_der,
            key_der: key.serialize_der(),
        })
    }

    /// Reads the identity from `net_dir/identity.json`; if it is missing, it is created and
    /// saved (on Unix readable by the owner only).
    pub fn load_or_create(net_dir: &Path) -> Result<Identity> {
        let path = identity_path(net_dir);
        // Only a missing file means "new machine": any other read error must not replace the
        // identity (every pairing would be lost).
        let existing = match std::fs::read(&path) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(NetError::Other(format!(
                    "{} not readable: {e}",
                    path.display()
                )));
            }
        };
        if let Some(b) = existing {
            let s: Stored = serde_json::from_slice(&b)
                .map_err(|e| NetError::Other(format!("{}: {e}", path.display())))?;
            if s.format != FORMAT {
                return Err(NetError::Other(format!(
                    "{}: unknown format {}",
                    path.display(),
                    s.format
                )));
            }
            let cert_der = unhex(&s.cert)
                .ok_or_else(|| NetError::Other(format!("{}: certificate", path.display())))?;
            let key_der =
                unhex(&s.key).ok_or_else(|| NetError::Other(format!("{}: key", path.display())))?;
            return Ok(Identity {
                fingerprint: Fingerprint::of(&cert_der),
                cert_der,
                key_der,
            });
        }
        let id = Identity::generate()?;
        let s = Stored {
            format: FORMAT.into(),
            cert: hex(&id.cert_der),
            key: hex(&id.key_der),
        };
        let b = serde_json::to_vec_pretty(&s).map_err(|e| NetError::Other(e.to_string()))?;
        crate::config::write_private(&path, &b)?;
        Ok(id)
    }
}

/// Validity of the self-signed certificate for browsers ([`browser_certificate`]): browsers
/// (Apple's in particular) refuse longer ones for TLS servers, even when the user trusts them.
pub const BROWSER_CERT_DAYS: i64 = 825;
/// A browser certificate with less validity left is replaced when the listener starts.
const BROWSER_RENEW_DAYS: i64 = 30;
const BROWSER_FORMAT: &str = "flown6-browser-cert/1";
const DAY_MS: i64 = 86_400_000;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredBrowser {
    format: String,
    cert: String,
    key: String,
    /// Host names and addresses in the certificate (subject alternative names).
    names: Vec<String>,
    not_after_ms: i64,
}

pub fn browser_cert_path(net_dir: &Path) -> PathBuf {
    net_dir.join("browser-cert.json")
}

/// Self-signed certificate for browser access (server mode, ADR 0079) when no certificate of
/// the organisation is configured. Unlike the node's own identity (pinned by fingerprint, so its
/// names and dates do not matter) a browser checks the name and the validity: the certificate
/// names this machine (`names`: host names and IP addresses) and is valid for
/// [`BROWSER_CERT_DAYS`], so it can be trusted once on the clients. Kept in
/// `<net>/browser-cert.json`; made anew when it is missing, unreadable, runs out within 30 days
/// or the names of the machine changed.
pub fn browser_certificate(net_dir: &Path, names: &[String], now_ms: i64) -> Result<Identity> {
    let path = browser_cert_path(net_dir);
    let mut wanted: Vec<String> = names
        .iter()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    wanted.sort();
    wanted.dedup();
    if let Ok(b) = std::fs::read(&path)
        && let Ok(s) = serde_json::from_slice::<StoredBrowser>(&b)
        && s.format == BROWSER_FORMAT
        && s.names == wanted
        && s.not_after_ms - now_ms > BROWSER_RENEW_DAYS * DAY_MS
        && let (Some(cert_der), Some(key_der)) = (unhex(&s.cert), unhex(&s.key))
    {
        return Ok(Identity {
            fingerprint: Fingerprint::of(&cert_der),
            cert_der,
            key_der,
        });
    }
    let key = rcgen::KeyPair::generate().map_err(|e| NetError::Tls(e.to_string()))?;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())
        .map_err(|e| NetError::Tls(e.to_string()))?;
    for n in &wanted {
        params
            .subject_alt_names
            .push(match n.parse::<std::net::IpAddr>() {
                Ok(ip) => rcgen::SanType::IpAddress(ip),
                Err(_) => rcgen::SanType::DnsName(
                    n.clone()
                        .try_into()
                        .map_err(|e: rcgen::Error| NetError::Tls(format!("{n}: {e}")))?,
                ),
            });
    }
    let host = wanted
        .iter()
        .find(|n| n.parse::<std::net::IpAddr>().is_err())
        .cloned()
        .unwrap_or_else(|| "FLOW".into());
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, format!("FLOW {host}"));
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let not_before = now_ms - DAY_MS;
    let not_after = now_ms + BROWSER_CERT_DAYS * DAY_MS;
    let (y, m, d) = date_of(not_before);
    params.not_before = rcgen::date_time_ymd(y, m, d);
    let (y, m, d) = date_of(not_after);
    params.not_after = rcgen::date_time_ymd(y, m, d);
    let cert = params
        .self_signed(&key)
        .map_err(|e| NetError::Tls(e.to_string()))?;
    let id = Identity {
        fingerprint: Fingerprint::of(cert.der()),
        cert_der: cert.der().to_vec(),
        key_der: key.serialize_der(),
    };
    let s = StoredBrowser {
        format: BROWSER_FORMAT.into(),
        cert: hex(&id.cert_der),
        key: hex(&id.key_der),
        names: wanted,
        // Whole days: `date_of` cuts the time of day.
        not_after_ms: not_after - not_after.rem_euclid(DAY_MS),
    };
    let b = serde_json::to_vec_pretty(&s).map_err(|e| NetError::Other(e.to_string()))?;
    crate::config::write_private(&path, &b)?;
    // The certificate alone (public), to be trusted on the clients.
    let _ = std::fs::write(
        browser_cert_pem_path(net_dir),
        pem_certificate(&id.cert_der),
    );
    Ok(id)
}

/// The browser certificate as PEM next to `browser-cert.json`, for importing on the clients.
pub fn browser_cert_pem_path(net_dir: &Path) -> PathBuf {
    net_dir.join("browser-cert.pem")
}

/// `-----BEGIN CERTIFICATE-----` block of a DER certificate (Base64, 64 characters a line).
fn pem_certificate(der: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b = String::with_capacity(der.len() * 4 / 3 + 4);
    for c in der.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= c.len() {
                b.push(B64[(n >> shift & 63) as usize] as char);
            } else {
                b.push('=');
            }
        }
    }
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in b.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(line));
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

/// Day (UTC) of `ms` as year, month, day, for certificate dates.
fn date_of(ms: i64) -> (i32, u8, u8) {
    // Days since 1970-01-01 to a civil date (H. Hinnant's algorithm).
    let z = ms.div_euclid(DAY_MS) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_certificate_names_the_machine_and_is_renewed() {
        let dir = tempfile::tempdir().expect("tmp");
        let now = 1_790_000_000_000; // 2026-09
        let names = vec![
            "lab-pc".to_string(),
            "192.168.1.20".to_string(),
            "localhost".into(),
        ];
        let a = browser_certificate(dir.path(), &names, now).expect("create");
        // Same names, later: the same certificate.
        let b = browser_certificate(dir.path(), &names, now + 100 * DAY_MS).expect("load");
        assert_eq!(a.fingerprint, b.fingerprint);
        // Shortly before it runs out, or with other names: a new one.
        let c = browser_certificate(dir.path(), &names, now + (BROWSER_CERT_DAYS - 10) * DAY_MS)
            .expect("renew");
        assert_ne!(a.fingerprint, c.fingerprint);
        let other = vec!["lab-pc2".to_string()];
        let d = browser_certificate(dir.path(), &other, now).expect("names");
        assert_ne!(c.fingerprint, d.fingerprint);
        // The certificate carries the names (DER contains the DNS name and the IPv4 bytes).
        let der = &a.cert_der;
        assert!(der.windows(6).any(|w| w == b"lab-pc"));
        assert!(der.windows(4).any(|w| w == [192, 168, 1, 20]));
        assert_eq!(
            pem_certificate(b"Man"),
            "-----BEGIN CERTIFICATE-----\nTWFu\n-----END CERTIFICATE-----\n"
        );
        assert!(pem_certificate(b"Ma").contains("\nTWE=\n"));
        assert!(pem_certificate(b"M").contains("\nTQ==\n"));
        assert!(browser_cert_pem_path(dir.path()).is_file());
        assert_eq!(date_of(0), (1970, 1, 1));
        assert_eq!(date_of(1_767_225_600_000), (2026, 1, 1));
        assert_eq!(date_of(1_709_164_800_000), (2024, 2, 29));
    }

    #[test]
    fn identity_is_created_once_and_reloaded() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = Identity::load_or_create(dir.path()).expect("create");
        let b = Identity::load_or_create(dir.path()).expect("load");
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.key_der, b.key_der);
        assert_eq!(a.fingerprint.id().len(), 16);
        assert_eq!(
            Fingerprint::parse(&a.fingerprint.hex()),
            Some(a.fingerprint)
        );
        assert_eq!(a.fingerprint.short().len(), 19);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(identity_path(dir.path()))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "readable by the owner only");
        }
    }
}
