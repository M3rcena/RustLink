use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rustlink_protocol::DeviceId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::CertFingerprint;
use crate::identity::write_atomic_file;

#[derive(Debug, Error)]
pub enum TrustError {
    #[error("trust store I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("trust store JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("trust store lock poisoned")]
    LockPoisoned,
}

/// Pinned TLS certificate record for a paired peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub device_id: DeviceId,
    pub name: String,
    pub fingerprint: CertFingerprint,
    pub paired_at_secs: u64,
}

/// Thread-safe TOFU trust store mapping paired [`DeviceId`]s to pinned
/// certificate fingerprints, persisted atomically as mode-`0600` JSON.
#[derive(Debug, Clone)]
pub struct TrustStore {
    path: Option<PathBuf>,
    peers: Arc<RwLock<HashMap<DeviceId, TrustedPeer>>>,
}

impl TrustStore {
    /// Creates an in-memory-only trust store (useful for testing).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            peers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Opens or initializes a disk-backed trust store at `path`.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, TrustError> {
        let path = path.into();
        let peers = if path.exists() {
            let raw = fs::read_to_string(&path)?;
            let list: Vec<TrustedPeer> = serde_json::from_str(&raw)?;
            list.into_iter().map(|p| (p.device_id, p)).collect()
        } else {
            HashMap::new()
        };

        Ok(Self {
            path: Some(path),
            peers: Arc::new(RwLock::new(peers)),
        })
    }

    /// Pins a peer's certificate fingerprint and persists the store.
    pub fn trust_peer(
        &self,
        device_id: DeviceId,
        name: impl Into<String>,
        fingerprint: CertFingerprint,
    ) -> Result<TrustedPeer, TrustError> {
        let paired_at_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());

        let record = TrustedPeer {
            device_id,
            name: name.into(),
            fingerprint,
            paired_at_secs,
        };

        let snapshot = {
            let mut guard = self.peers.write().map_err(|_| TrustError::LockPoisoned)?;
            guard.insert(device_id, record.clone());
            guard.values().cloned().collect::<Vec<_>>()
        };

        self.persist_snapshot(&snapshot)?;
        Ok(record)
    }

    /// Removes a peer from the trust store. Returns `true` if the peer was present.
    pub fn revoke_peer(&self, device_id: &DeviceId) -> Result<bool, TrustError> {
        let (removed, snapshot) = {
            let mut guard = self.peers.write().map_err(|_| TrustError::LockPoisoned)?;
            let removed = guard.remove(device_id).is_some();
            let snapshot = guard.values().cloned().collect::<Vec<_>>();
            (removed, snapshot)
        };

        if removed {
            self.persist_snapshot(&snapshot)?;
        }
        Ok(removed)
    }

    /// Looks up a trusted peer by [`DeviceId`].
    pub fn get(&self, device_id: &DeviceId) -> Result<Option<TrustedPeer>, TrustError> {
        let guard = self.peers.read().map_err(|_| TrustError::LockPoisoned)?;
        Ok(guard.get(device_id).cloned())
    }

    /// Verifies whether `(device_id, fingerprint)` matches a pinned trusted peer.
    ///
    /// Returns:
    /// - `Ok(VerificationOutcome::Trusted)` if device is paired AND fingerprint matches.
    /// - `Ok(VerificationOutcome::Unknown)` if device is not paired yet.
    /// - `Ok(VerificationOutcome::FingerprintMismatch { expected })` if device is paired
    ///   but presented a DIFFERENT certificate (potential MITM / key rotation).
    pub fn verify_peer(
        &self,
        device_id: &DeviceId,
        presented: CertFingerprint,
    ) -> Result<VerificationOutcome, TrustError> {
        let guard = self.peers.read().map_err(|_| TrustError::LockPoisoned)?;
        match guard.get(device_id) {
            None => Ok(VerificationOutcome::Unknown),
            Some(peer) if peer.fingerprint == presented => Ok(VerificationOutcome::Trusted),
            Some(peer) => Ok(VerificationOutcome::FingerprintMismatch {
                expected: peer.fingerprint,
            }),
        }
    }

    /// Lists all currently trusted peers sorted by device ID.
    pub fn list(&self) -> Result<Vec<TrustedPeer>, TrustError> {
        let guard = self.peers.read().map_err(|_| TrustError::LockPoisoned)?;
        let mut peers: Vec<TrustedPeer> = guard.values().cloned().collect();
        peers.sort_by_key(|p| p.device_id);
        Ok(peers)
    }

    fn persist_snapshot(&self, peers: &[TrustedPeer]) -> Result<(), TrustError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(peers)?;
        write_atomic_file(path, &json, 0o600)?;
        Ok(())
    }

    /// Returns the backing file path, if disk-backed.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

/// Result of verifying a peer's TLS certificate against [`TrustStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationOutcome {
    /// Paired device presenting its pinned certificate.
    Trusted,
    /// Device has not been paired yet.
    Unknown,
    /// Paired device ID presenting a different certificate (possible MITM or key reset).
    FingerprintMismatch { expected: CertFingerprint },
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn trust_store_pin_verify_revoke_and_reload() {
        let dir = tempdir();
        assert!(dir.is_ok());
        if let Ok(dir) = dir {
            let file = dir.path().join("trusted_peers.json");
            let store = TrustStore::open(&file);
            assert!(store.is_ok());

            if let Ok(store) = store {
                let id = DeviceId::generate();
                let fp = CertFingerprint::from_cert_der(b"good-cert");
                let bad_fp = CertFingerprint::from_cert_der(b"mitm-cert");

                assert_eq!(
                    store.verify_peer(&id, fp).ok(),
                    Some(VerificationOutcome::Unknown)
                );
                assert!(store.trust_peer(id, "My Phone", fp).is_ok());
                assert_eq!(
                    store.verify_peer(&id, fp).ok(),
                    Some(VerificationOutcome::Trusted)
                );
                assert_eq!(
                    store.verify_peer(&id, bad_fp).ok(),
                    Some(VerificationOutcome::FingerprintMismatch { expected: fp })
                );

                // Reload from disk and verify persistence
                let reloaded = TrustStore::open(&file);
                assert!(reloaded.is_ok());
                if let Ok(reloaded) = reloaded {
                    assert_eq!(
                        reloaded.verify_peer(&id, fp).ok(),
                        Some(VerificationOutcome::Trusted)
                    );
                    assert_eq!(reloaded.revoke_peer(&id).ok(), Some(true));
                    assert_eq!(
                        reloaded.verify_peer(&id, fp).ok(),
                        Some(VerificationOutcome::Unknown)
                    );
                }
            }
        }
    }
}
