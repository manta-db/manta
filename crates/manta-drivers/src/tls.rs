//! `rustls` client configuration for TLS / mTLS database connections.
//!
//! Crypto provider: **ring**, passed explicitly via
//! `ClientConfig::builder_with_provider`, so no process-level default provider
//! is required. Driver crates must use rustls 0.23 with the same provider.

use std::sync::Arc;

use manta_core::connection::TlsConfig;
use manta_core::error::{MantaError, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

/// Builds a client config: system roots + optional `ca_cert_path`, optional
/// client certificate chain (`client_cert_path`) with its private key given as
/// PEM in `client_key_pem` (sourced from the keyring, never from config).
///
/// With `danger_accept_invalid_certs` the server certificate is NOT validated
/// (expired, self-signed, wrong host, unknown CA all pass); only handshake
/// signatures are still checked. Use for local/dev servers only.
pub fn build_rustls_config(cfg: &TlsConfig, client_key_pem: Option<&str>) -> Result<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| MantaError::Connection(format!("TLS protocol setup failed: {e}")))?;

    let builder = if cfg.danger_accept_invalid_certs {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCert(provider.clone())))
    } else {
        builder.with_root_certificates(load_roots(cfg)?)
    };

    match (&cfg.client_cert_path, client_key_pem) {
        (Some(cert_path), Some(key_pem)) => {
            let chain = read_certs(cert_path)?;
            let key = rustls_pemfile::private_key(&mut key_pem.as_bytes())
                .map_err(|e| MantaError::Auth(format!("invalid TLS client key PEM: {e}")))?
                .ok_or_else(|| {
                    MantaError::Auth("TLS client key PEM contains no private key".into())
                })?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|e| MantaError::Auth(format!("TLS client certificate/key mismatch: {e}")))
        }
        (Some(p), None) => Err(MantaError::Auth(format!(
            "TLS client certificate {} configured but no client key is stored",
            p.display()
        ))),
        (None, Some(_)) => Err(MantaError::Auth(
            "TLS client key is stored but no client certificate path is configured".into(),
        )),
        (None, None) => Ok(builder.with_no_client_auth()),
    }
}

fn load_roots(cfg: &TlsConfig) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    // Individual unusable system certs are ignored; the rest remain valid.
    for c in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(c);
    }
    if let Some(path) = &cfg.ca_cert_path {
        let certs = read_certs(path)?;
        for c in certs {
            roots.add(c).map_err(|e| {
                MantaError::Connection(format!("invalid CA certificate in {}: {e}", path.display()))
            })?;
        }
    }
    Ok(roots)
}

fn read_certs(path: &std::path::Path) -> Result<Vec<CertificateDer<'static>>> {
    let pem = std::fs::read(path).map_err(|e| {
        MantaError::Connection(format!("cannot read certificate {}: {e}", path.display()))
    })?;
    let certs = rustls_pemfile::certs(&mut pem.as_slice())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| {
            MantaError::Connection(format!("cannot parse certificate {}: {e}", path.display()))
        })?;
    if certs.is_empty() {
        return Err(MantaError::Connection(format!(
            "no PEM certificates found in {}",
            path.display()
        )));
    }
    Ok(certs)
}

/// DANGEROUS: accepts every server certificate. Handshake signatures are still
/// verified against the provider's supported algorithms.
#[derive(Debug)]
struct AcceptAnyServerCert(Arc<CryptoProvider>);

impl AcceptAnyServerCert {
    fn algs(&self) -> &WebPkiSupportedAlgorithms {
        &self.0.signature_verification_algorithms
    }
}

impl ServerCertVerifier for AcceptAnyServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, self.algs())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, self.algs())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs().supported_schemes()
    }
}
