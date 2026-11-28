//! Mutual TLS without a certificate authority. Only the fingerprint is trusted:
//! - The client expects the node's fingerprint confirmed during pairing ([`client_config`]).
//!   Only during pairing itself is it still unknown; then the code confirms the fingerprints.
//! - The node requires a client certificate. The handshake signature is checked (the client
//!   holds the key); the mapping to a paired orchestrator then happens via the fingerprint
//!   ([`peer_fingerprint`]).

use crate::identity::{Fingerprint, Identity};
use crate::{NetError, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme,
};
use std::sync::Arc;

/// Name in the TLS handshake (SNI); it is not checked, only the fingerprint is.
pub const SERVER_NAME: &str = "flown6-node";

pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn algs() -> WebPkiSupportedAlgorithms {
    rustls::crypto::ring::default_provider().signature_verification_algorithms
}

fn cert_and_key(id: &Identity) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    (
        vec![CertificateDer::from(id.cert_der.clone())],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.key_der.clone())),
    )
}

#[derive(Debug)]
struct AnyClientCert {
    algs: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for AnyClientCert {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

#[derive(Debug)]
struct PinnedServer {
    expected: Option<Fingerprint>,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self.expected {
            Some(fp) if Fingerprint::of(end_entity) != fp => Err(rustls::Error::General(
                "The node's certificate does not match the paired fingerprint".into(),
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// TLS configuration of a node: requires a client certificate.
pub fn server_config(id: &Identity) -> Result<Arc<ServerConfig>> {
    let (certs, key) = cert_and_key(id);
    let mut c = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| NetError::Tls(e.to_string()))?
        .with_client_cert_verifier(Arc::new(AnyClientCert { algs: algs() }))
        .with_single_cert(certs, key)
        .map_err(|e| NetError::Tls(e.to_string()))?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

/// TLS configuration for browsers (ADR 0079): no client certificate. With `cert_file` and
/// `key_file` (PEM) the certificate an organisation issued for this machine; without them the
/// self-signed certificate of the node, which browsers warn about.
pub fn browser_server_config(
    id: &Identity,
    cert_file: &str,
    key_file: &str,
) -> Result<Arc<ServerConfig>> {
    use rustls::pki_types::pem::PemObject;
    let (certs, key) = if cert_file.trim().is_empty() {
        cert_and_key(id)
    } else {
        let certs = CertificateDer::pem_file_iter(cert_file.trim())
            .and_then(|it| it.collect::<std::result::Result<Vec<_>, _>>())
            .map_err(|e| NetError::Tls(format!("certificate {}: {e}", cert_file.trim())))?;
        if certs.is_empty() {
            return Err(NetError::Tls(format!(
                "certificate {}: no certificate in the file",
                cert_file.trim()
            )));
        }
        let key = PrivateKeyDer::from_pem_file(key_file.trim())
            .map_err(|e| NetError::Tls(format!("key {}: {e}", key_file.trim())))?;
        (certs, key)
    };
    let mut c = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| NetError::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| NetError::Tls(e.to_string()))?;
    // HTTP/2 first: a browser then sends all requests of a tab (tiles, lists, the long-polling
    // agent search) as streams over one connection instead of queueing behind its limit of six
    // HTTP/1.1 connections per server. HTTP/1.1 stays for clients without HTTP/2.
    c.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

/// TLS configuration of a client; `expected` is the fingerprint of the node (`None` during pairing).
pub fn client_config(id: &Identity, expected: Option<Fingerprint>) -> Result<Arc<ClientConfig>> {
    let (certs, key) = cert_and_key(id);
    let mut c = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| NetError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServer {
            expected,
            algs: algs(),
        }))
        .with_client_auth_cert(certs, key)
        .map_err(|e| NetError::Tls(e.to_string()))?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

/// Fingerprint of the peer's certificate.
pub fn peer_fingerprint(certs: Option<&[CertificateDer<'_>]>) -> Option<Fingerprint> {
    certs
        .and_then(|c| c.first())
        .map(|c| Fingerprint::of(c.as_ref()))
}

pub fn server_name() -> ServerName<'static> {
    ServerName::try_from(SERVER_NAME)
        .unwrap_or_else(|_| ServerName::from(std::net::IpAddr::from([127, 0, 0, 1])))
}
