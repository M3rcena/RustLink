use std::sync::{Arc, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::version::TLS13;
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error as RustlsError, ServerConfig,
    SignatureScheme,
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use thiserror::Error;

use crate::{DeviceIdentity, IdentityError};

static PROVIDER_INIT: OnceLock<()> = OnceLock::new();

#[derive(Debug, Error)]
pub enum TlsError {
    #[error("identity error: {0}")]
    Identity(#[from] IdentityError),
    #[error("TLS configuration error: {0}")]
    Rustls(#[from] RustlsError),
}

/// Installs the `aws-lc-rs` provider as process default if not already set.
pub fn ensure_crypto_provider() {
    PROVIDER_INIT.get_or_init(|| {
        let _ = default_provider().install_default();
    });
}

/// Builds a TLS 1.3-only mutual-auth [`ServerConfig`].
///
/// The handshake verifies private-key possession via TLS 1.3 `CertificateVerify`;
/// certificate pinning and pairing authorization happen at the session layer
/// once the peer's `Hello` identifies its `DeviceId`.
pub fn build_server_config(identity: &DeviceIdentity) -> Result<Arc<ServerConfig>, TlsError> {
    ensure_crypto_provider();
    let provider = Arc::new(default_provider());
    let verifier = Arc::new(TofuPeerVerifier::new(Arc::clone(&provider)));

    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(identity.cert_chain(), identity.private_key()?)?;

    Ok(Arc::new(config))
}

/// Builds a TLS 1.3-only mutual-auth [`ClientConfig`].
///
/// See [`build_server_config`] for the two-stage handshake + TOFU trust model.
pub fn build_client_config(identity: &DeviceIdentity) -> Result<Arc<ClientConfig>, TlsError> {
    ensure_crypto_provider();
    let provider = Arc::new(default_provider());
    let verifier = Arc::new(TofuPeerVerifier::new(Arc::clone(&provider)));

    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(identity.cert_chain(), identity.private_key()?)?;

    Ok(Arc::new(config))
}

/// Verifier for peer-to-peer self-signed Ed25519 certificates under TOFU pinning.
///
/// Strictly requires TLS 1.3 and verifies cryptographic proof of private key
/// possession (`verify_tls13_signature`), while delegating certificate trust
/// decisions to the application-level [`crate::TrustStore`] so both paired
/// pinning and initial SAS pairing work securely over mutual TLS.
#[derive(Debug)]
struct TofuPeerVerifier {
    provider: Arc<CryptoProvider>,
}

impl TofuPeerVerifier {
    const fn new(provider: Arc<CryptoProvider>) -> Self {
        Self { provider }
    }
}

impl ServerCertVerifier for TofuPeerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        if end_entity.is_empty() {
            return Err(RustlsError::NoCertificatesPresented);
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::InappropriateHandshakeMessage {
            expect_types: vec![],
            got_type: rustls::HandshakeType::CertificateVerify,
        })
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ClientCertVerifier for TofuPeerVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        if end_entity.is_empty() {
            return Err(RustlsError::NoCertificatesPresented);
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::InappropriateHandshakeMessage {
            expect_types: vec![],
            got_type: rustls::HandshakeType::CertificateVerify,
        })
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use rustlink_protocol::DeviceId;

    use super::*;

    #[test]
    fn builds_tls13_server_and_client_configs() {
        let identity = DeviceIdentity::generate(DeviceId::generate());
        assert!(identity.is_ok());
        if let Ok(identity) = identity {
            assert!(build_server_config(&identity).is_ok());
            assert!(build_client_config(&identity).is_ok());
        }
    }
}
