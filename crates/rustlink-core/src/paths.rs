use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use thiserror::Error;

/// Errors resolving or preparing XDG runtime and data directories.
#[derive(Debug, Error)]
pub enum PathsError {
    /// Failed to determine standard XDG project directories.
    #[error("unable to resolve XDG directories for current user")]
    NoProjectDirs,
    /// Invalid instance name (prevents path traversal).
    #[error("invalid instance name '{0}': use only ASCII alphanumerics, '-' or '_'")]
    InvalidInstanceName(String),
    /// Filesystem I/O failure.
    #[error("failed to create runtime/config directory: {0}")]
    Io(#[from] std::io::Error),
}

/// Resolved filesystem paths for a RustLink daemon instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// Directory containing `config.toml`.
    pub config_dir: PathBuf,
    /// Directory containing persistent identity keys and `trusted_peers.json`.
    pub data_dir: PathBuf,
    /// Directory containing the ephemeral IPC Unix socket.
    pub runtime_dir: PathBuf,
    /// Full path to the daemon IPC socket.
    pub socket_path: PathBuf,
}

impl AppPaths {
    /// Resolves standard XDG paths, optionally scoped to a named `instance`
    /// (for running multiple local daemons side-by-side during real-time testing).
    pub fn resolve(instance: Option<&str>) -> Result<Self, PathsError> {
        let proj =
            ProjectDirs::from("io", "rustlink", "rustlink").ok_or(PathsError::NoProjectDirs)?;

        let suffix = match instance {
            Some(name) => {
                validate_instance_name(name)?;
                Some(format!("instances/{name}"))
            }
            None => None,
        };

        let mut config_dir = proj.config_dir().to_path_buf();
        let mut data_dir = proj.data_local_dir().to_path_buf();
        let mut runtime_dir = proj
            .runtime_dir()
            .map_or_else(fallback_runtime_dir, Path::to_path_buf);

        if let Some(sub) = suffix {
            config_dir = config_dir.join(&sub);
            data_dir = data_dir.join(&sub);
            runtime_dir = runtime_dir.join(sub);
        }

        let socket_path = runtime_dir.join("daemon.sock");
        Ok(Self {
            config_dir,
            data_dir,
            runtime_dir,
            socket_path,
        })
    }

    /// Creates self-contained paths rooted inside `base_dir` (ideal for tests or portable runs).
    pub fn from_root(base_dir: impl AsRef<Path>) -> Self {
        let base = base_dir.as_ref();
        let config_dir = base.join("config");
        let data_dir = base.join("data");
        let runtime_dir = base.join("run");
        let socket_path = runtime_dir.join("daemon.sock");
        Self {
            config_dir,
            data_dir,
            runtime_dir,
            socket_path,
        }
    }

    /// Path to `config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Path to directory storing Ed25519 identity certificate & key.
    pub fn identity_dir(&self) -> PathBuf {
        self.data_dir.join("identity")
    }

    /// Path to `trusted_peers.json`.
    pub fn trust_store_file(&self) -> PathBuf {
        self.data_dir.join("trusted_peers.json")
    }

    /// Path to `linked_phone.json` storing the user-selected Bluetooth phone.
    pub fn linked_phone_file(&self) -> PathBuf {
        self.data_dir.join("linked_phone.json")
    }

    /// Ensures config, data, and runtime directories exist with private `0700` permissions.
    pub fn ensure_dirs(&self) -> Result<(), PathsError> {
        for dir in [&self.config_dir, &self.data_dir, &self.runtime_dir] {
            if !dir.exists() {
                fs::create_dir_all(dir)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }
}

fn validate_instance_name(name: &str) -> Result<(), PathsError> {
    let valid = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if valid {
        Ok(())
    } else {
        Err(PathsError::InvalidInstanceName(name.to_owned()))
    }
}

fn fallback_runtime_dir() -> PathBuf {
    let user = env::var("USER").unwrap_or_else(|_| "user".to_owned());
    env::temp_dir().join(format!("rustlink-{user}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal_in_instance_name() {
        assert!(AppPaths::resolve(Some("../escape")).is_err());
        assert!(AppPaths::resolve(Some("a/b")).is_err());
        assert!(AppPaths::resolve(Some("")).is_err());
        assert!(AppPaths::resolve(Some("phone-sim_1")).is_ok());
    }
}
