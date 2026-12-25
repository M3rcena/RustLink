use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

pub const FINGERPRINT_LEN: usize = 32;

const SAS_DOMAIN: &[u8] = b"rustlink-sas-v1";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FingerprintError {
    #[error("invalid fingerprint length: expected 64 hex chars, got {0}")]
    InvalidLength(usize),
    #[error("invalid hex character in fingerprint")]
    InvalidHex,
}

/// SHA-256 digest of a peer's DER-encoded X.509 certificate.
///
/// Compared in constant time via `subtle::ConstantTimeEq`.
#[derive(Clone, Copy, Eq)]
pub struct CertFingerprint([u8; FINGERPRINT_LEN]);

impl PartialEq for CertFingerprint {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Hash for CertFingerprint {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl CertFingerprint {
    pub fn from_cert_der(der: &[u8]) -> Self {
        let digest = Sha256::digest(der);
        let mut bytes = [0u8; FINGERPRINT_LEN];
        bytes.copy_from_slice(&digest);
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; FINGERPRINT_LEN] {
        &self.0
    }

    pub fn to_hex(self) -> String {
        let mut out = String::with_capacity(FINGERPRINT_LEN * 2);
        for byte in self.0 {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// First 8 bytes formatted as uppercase colon-separated hex for compact display.
    pub fn short_display(&self) -> String {
        let mut out = String::with_capacity(23);
        for (idx, byte) in self.0.iter().take(8).enumerate() {
            use std::fmt::Write as _;
            if idx > 0 {
                out.push(':');
            }
            let _ = write!(out, "{byte:02X}");
        }
        out
    }

    /// Derives a symmetric 6-digit pairing verification code (SAS) from both
    /// peers' certificate fingerprints. Ordering is canonicalized so both sides
    /// compute identical codes independently.
    pub fn pairing_code(&self, peer: &Self) -> PairingCode {
        let (first, second) = if self.0 <= peer.0 {
            (&self.0, &peer.0)
        } else {
            (&peer.0, &self.0)
        };

        let mut hasher = Sha256::new();
        hasher.update(SAS_DOMAIN);
        hasher.update(first);
        hasher.update(second);
        let digest = hasher.finalize();

        let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
        PairingCode(num)
    }
}

impl fmt::Debug for CertFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CertFingerprint({})", self.short_display())
    }
}

impl fmt::Display for CertFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl FromStr for CertFingerprint {
    type Err = FingerprintError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = s.as_bytes();
        if bytes.len() != FINGERPRINT_LEN * 2 {
            return Err(FingerprintError::InvalidLength(bytes.len()));
        }
        let mut out = [0u8; FINGERPRINT_LEN];
        let (chunks, _) = bytes.as_chunks::<2>();
        for (i, &[hi_b, lo_b]) in chunks.iter().enumerate() {
            let hi = decode_nibble(hi_b).ok_or(FingerprintError::InvalidHex)?;
            let lo = decode_nibble(lo_b).ok_or(FingerprintError::InvalidHex)?;
            out[i] = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

const fn decode_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl Serialize for CertFingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for CertFingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

/// 6-digit Short Authentication String formatted as `XXX-XXX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PairingCode(u32);

impl PairingCode {
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

impl fmt::Display for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:03}-{:03}", self.0 / 1000, self.0 % 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_hex_roundtrip_and_sas_symmetry() {
        let a = CertFingerprint::from_cert_der(b"peer-a-cert");
        let b = CertFingerprint::from_cert_der(b"peer-b-cert");

        let parsed = CertFingerprint::from_str(&a.to_hex());
        assert_eq!(parsed, Ok(a));
        assert_ne!(a, b);

        assert_eq!(a.pairing_code(&b), b.pairing_code(&a));
        let formatted = a.pairing_code(&b).to_string();
        assert_eq!(formatted.len(), 7);
        assert_eq!(formatted.as_bytes()[3], b'-');
    }

    #[test]
    fn rejects_invalid_hex() {
        assert!(matches!(
            CertFingerprint::from_str("abcd"),
            Err(FingerprintError::InvalidLength(4))
        ));
        assert!(matches!(
            CertFingerprint::from_str(&"z".repeat(64)),
            Err(FingerprintError::InvalidHex)
        ));
    }
}
