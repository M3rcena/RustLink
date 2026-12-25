use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::str::FromStr;

use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ED25519};
use rustlink_protocol::DeviceId;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::CertFingerprint;

const DEVICE_ID_FILE: &str = "device_id";
const CERT_FILE: &str = "identity.cert.pem";
const KEY_FILE: &str = "identity.key.pem";

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("identity I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("certificate generation failed: {0}")]
    CertGen(#[from] rcgen::Error),
    #[error("PEM parse error: {0}")]
    Pem(#[from] rustls_pki_types::pem::Error),
    #[error("corrupted device_id file: {0}")]
    InvalidDeviceId(#[from] rustlink_protocol::DeviceIdError),
    /// Only a subset of (`device_id`, cert, key) exists on disk. Fail closed
    /// instead of silently rotating identity and breaking existing pairings.
    #[error("incomplete identity files in directory; refuse to overwrite automatically")]
    IncompleteIdentity,
}

/// Persistent local device identity backed by a self-signed Ed25519 X.509 keypair.
pub struct DeviceIdentity {
    device_id: DeviceId,
    cert_der: CertificateDer<'static>,
    key_pem: Zeroizing<String>,
    fingerprint: CertFingerprint,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id)
            .field("fingerprint", &self.fingerprint)
            .field("key_pem", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// Generates an ephemeral in-memory Ed25519 identity (useful for tests).
    pub fn generate(device_id: DeviceId) -> Result<Self, IdentityError> {
        let key_pair = KeyPair::generate_for(&PKCS_ED25519)?;
        let san = format!("{device_id}.rustlink.local");
        let mut params = CertificateParams::new(vec![san])?;

        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, device_id.to_string());
        dn.push(DnType::OrganizationName, "RustLink");
        params.distinguished_name = dn;

        let cert = params.self_signed(&key_pair)?;
        let cert_der = cert.der().clone();
        let key_pem = Zeroizing::new(key_pair.serialize_pem());
        let fingerprint = CertFingerprint::from_cert_der(cert_der.as_ref());

        Ok(Self {
            device_id,
            cert_der,
            key_pem,
            fingerprint,
        })
    }

    /// Loads an existing identity from `dir`, or generates and persists a new one.
    /// Private key files are created with mode `0600` inside a `0700` directory.
    pub fn load_or_generate(dir: &Path) -> Result<Self, IdentityError> {
        ensure_private_dir(dir)?;

        let id_path = dir.join(DEVICE_ID_FILE);
        let cert_path = dir.join(CERT_FILE);
        let key_path = dir.join(KEY_FILE);

        let present = [id_path.exists(), cert_path.exists(), key_path.exists()];
        if present.iter().all(|&exists| exists) {
            return Self::load_from_dir(dir);
        }
        if present.iter().any(|&exists| exists) {
            return Err(IdentityError::IncompleteIdentity);
        }

        let identity = Self::generate(DeviceId::generate())?;
        identity.save_to_dir(dir)?;
        Ok(identity)
    }

    /// Loads an existing identity from `dir`.
    pub fn load_from_dir(dir: &Path) -> Result<Self, IdentityError> {
        let id_raw = fs::read_to_string(dir.join(DEVICE_ID_FILE))?;
        let device_id = DeviceId::from_str(id_raw.trim())?;

        let cert_der = CertificateDer::from_pem_file(dir.join(CERT_FILE))?;
        let key_pem = Zeroizing::new(fs::read_to_string(dir.join(KEY_FILE))?);
        // Validate private key parses cleanly on load.
        let _ = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())?;

        let fingerprint = CertFingerprint::from_cert_der(cert_der.as_ref());
        Ok(Self {
            device_id,
            cert_der,
            key_pem,
            fingerprint,
        })
    }

    /// Persists the identity atomically into `dir`.
    pub fn save_to_dir(&self, dir: &Path) -> Result<(), IdentityError> {
        ensure_private_dir(dir)?;

        let cert_pem = encode_cert_pem(self.cert_der.as_ref());
        write_atomic_file(
            &dir.join(DEVICE_ID_FILE),
            self.device_id.to_string().as_bytes(),
            0o600,
        )?;
        write_atomic_file(&dir.join(CERT_FILE), cert_pem.as_bytes(), 0o644)?;
        write_atomic_file(&dir.join(KEY_FILE), self.key_pem.as_bytes(), 0o600)?;
        Ok(())
    }

    pub const fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub const fn fingerprint(&self) -> CertFingerprint {
        self.fingerprint
    }

    pub fn cert_chain(&self) -> Vec<CertificateDer<'static>> {
        vec![self.cert_der.clone()]
    }

    pub fn private_key(&self) -> Result<PrivateKeyDer<'static>, IdentityError> {
        Ok(PrivateKeyDer::from_pem_slice(self.key_pem.as_bytes())?)
    }
}

fn ensure_private_dir(dir: &Path) -> Result<(), std::io::Error> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn write_atomic_file(
    path: &Path,
    contents: &[u8],
    mode: u32,
) -> Result<(), std::io::Error> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));

    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;

    let mut file = options.open(&tmp_path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);

    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Encodes DER bytes into standard RFC 7468 PEM format without external base64 crates.
fn encode_cert_pem(der: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);

        b64.push(TABLE[usize::from(b0 >> 2)] as char);
        b64.push(TABLE[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))] as char);
        if chunk.len() > 1 {
            b64.push(TABLE[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))] as char);
        } else {
            b64.push('=');
        }
        if chunk.len() > 2 {
            b64.push(TABLE[usize::from(b2 & 0x3f)] as char);
        } else {
            b64.push('=');
        }
    }

    let mut pem = String::with_capacity(b64.len() + 96);
    pem.push_str("-----BEGIN CERTIFICATE-----\n");
    for line in b64.as_bytes().chunks(64) {
        if let Ok(s) = std::str::from_utf8(line) {
            pem.push_str(s);
            pem.push('\n');
        }
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn generate_persist_and_reload_identity() {
        let dir = tempdir();
        assert!(dir.is_ok());
        if let Ok(dir) = dir {
            let first = DeviceIdentity::load_or_generate(dir.path());
            assert!(first.is_ok());
            let second = DeviceIdentity::load_or_generate(dir.path());
            assert!(second.is_ok());

            if let (Ok(first), Ok(second)) = (first, second) {
                assert_eq!(first.device_id(), second.device_id());
                assert_eq!(first.fingerprint(), second.fingerprint());
                assert!(second.private_key().is_ok());
            }
        }
    }
}
