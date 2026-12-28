//! TLS server configuration with in-memory, hot-swappable certificates.
//!
//! A [`CertResolver`] holds the current [`CertifiedKey`] behind an [`ArcSwap`],
//! so certificate rotation is a lock-free atomic store with zero downtime and
//! no temp files.

use std::sync::Arc;

use arc_swap::ArcSwap;
use rustls::server::{ClientHello, ResolvesServerCert, ServerConfig};
use rustls::sign::CertifiedKey;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};

use crate::bundle::CertificateBundle;
use crate::error::SecurityError;

/// A `ResolvesServerCert` that serves the current certificate and supports
/// atomic hot-reload via [`CertResolver::update`].
pub struct CertResolver {
    current: ArcSwap<CertifiedKey>,
}

impl std::fmt::Debug for CertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertResolver").finish_non_exhaustive()
    }
}

impl CertResolver {
    /// Build a resolver from the given bundle.
    pub fn new(bundle: &CertificateBundle) -> Result<Arc<Self>, SecurityError> {
        Ok(Arc::new(Self {
            current: ArcSwap::from_pointee(certified_key(bundle)?),
        }))
    }

    /// Atomically replace the served certificate (used on rotation).
    pub fn update(&self, bundle: &CertificateBundle) -> Result<(), SecurityError> {
        self.current.store(Arc::new(certified_key(bundle)?));
        Ok(())
    }
}

impl ResolvesServerCert for CertResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.load_full())
    }
}

/// Build a `ServerConfig` that resolves its certificate via `resolver`.
///
/// No client authentication is required (matching a real Cast receiver).
pub fn server_config(resolver: Arc<dyn ResolvesServerCert>) -> Result<ServerConfig, SecurityError> {
    // Classic key-exchange groups only. The aws-lc-rs default provider
    // lists the hybrid post-quantum X25519MLKEM768 group first, so the
    // server picks it whenever a sender offers it — and some Android
    // Cast clients then abort the TLS 1.3 handshake (observed in the
    // wild: endless "tls handshake eof" retries while other senders
    // succeed; see #145). Classic groups interop with every Cast
    // sender, real Chromecast devices included, and the Cast security
    // model does not rest on the TLS key exchange anyway: trust is
    // established by the device-auth challenge after the handshake.
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![
        rustls::crypto::aws_lc_rs::kx_group::X25519,
        rustls::crypto::aws_lc_rs::kx_group::SECP256R1,
    ];
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| SecurityError::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    Ok(config)
}

fn certified_key(bundle: &CertificateBundle) -> Result<CertifiedKey, SecurityError> {
    let cert_chain = vec![CertificateDer::from(bundle.peer_cert_der.clone())];
    let key = load_private_key(&bundle.peer_key_pem)?;
    let signing_key = rustls::crypto::aws_lc_rs::sign::any_supported_type(&key)
        .map_err(|e| SecurityError::Tls(format!("unsupported private key: {e}")))?;
    Ok(CertifiedKey::new(cert_chain, signing_key))
}

fn load_private_key(pem: &[u8]) -> Result<PrivateKeyDer<'static>, SecurityError> {
    // Parses the first PKCS#8/PKCS#1/SEC1 private-key block (rustls-pki-types'
    // PemObject replaces the now-unmaintained rustls-pemfile crate).
    PrivateKeyDer::from_pem_slice(pem)
        .map_err(|e| SecurityError::Tls(format!("private key read: {e}")))
}
