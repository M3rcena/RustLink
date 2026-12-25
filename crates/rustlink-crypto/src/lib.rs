//! Device identity, TOFU certificate pinning, pairing SAS derivation, and
//! TLS 1.3 mutual-authentication configuration.

pub mod fingerprint;
pub mod identity;
pub mod tls;
pub mod trust;

pub use fingerprint::{CertFingerprint, FingerprintError, PairingCode};
pub use identity::{DeviceIdentity, IdentityError};
pub use tls::{TlsError, build_client_config, build_server_config, ensure_crypto_provider};
pub use trust::{TrustError, TrustStore, TrustedPeer};
