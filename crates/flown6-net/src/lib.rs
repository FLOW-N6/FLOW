//! Network mode of FLOW (ADR 0034): orchestrators and nodes on the same LAN.
//!
//! - [`identity`]: one self-signed certificate per machine; a machine is recognised by its
//!   SHA-256 fingerprint, not by names or addresses.
//! - [`tls`]: mutual TLS. The client pins the fingerprint of the node; the node requires a client
//!   certificate and checks its fingerprint against the paired orchestrators.
//! - [`pairing`]: one-time code that confirms both fingerprints.
//! - [`client`]: HTTP/1.1 over this connection.
//! - [`browser`], [`ldap`]: browser access to the cases of a case node (ADR 0079): settings,
//!   rights per case, sign-in against LDAP or Active Directory.
//! - [`config`]: `net/net.json` in the configuration folder: network mode on/off, roles, shares,
//!   nodes, paired orchestrators.
//!
//! - [`llm`]: OpenAI-compatible access to a language model for the agent search (ADR 0045) and
//!   to transcription and translation services (ADR 0071).
//! - [`download`]: downloads of AI models (ADR 0071), only on request of the user.
//!
//! Without network mode nothing in this crate is called (rule 2 of the implementation guide);
//! [`llm`] only when the agent search is switched on.

pub mod diag;
pub mod browser;
pub mod client;
pub mod config;
pub mod download;
pub mod identity;
pub mod ldap;
pub mod llm;
pub mod pairing;
pub mod tls;

pub use client::Client;
pub use config::{NetConfig, NodeEntry, PeerEntry, Role, Share};
pub use identity::{Fingerprint, Identity};

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS: {0}")]
    Tls(String),
    #[error("HTTP: {0}")]
    Http(String),
    #[error("Timeout: {0}")]
    Timeout(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, NetError>;

/// Default port of a node.
pub const DEFAULT_PORT: u16 = 7346;

/// Version of the protocol between orchestrator and node; both sides must share it.
pub const PROTOCOL: u32 = 1;

pub(crate) fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Random bytes from the system's random number generator.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    use ring::rand::SecureRandom;
    let mut b = [0u8; N];
    // Fails only if the system provides no randomness; then aborting is better than using a
    // predictable code or nonce.
    if ring::rand::SystemRandom::new().fill(&mut b).is_err() {
        panic!("No system random number generator available");
    }
    b
}

/// Host name (default for the name in network mode).
pub fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "FLOW".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn hex_roundtrip() {
        let b = [0u8, 1, 0xab, 0xff];
        assert_eq!(super::hex(&b), "0001abff");
        assert_eq!(super::unhex("0001abff").as_deref(), Some(&b[..]));
        assert_eq!(super::unhex("0g"), None);
        assert_eq!(super::unhex("abc"), None);
    }
}
