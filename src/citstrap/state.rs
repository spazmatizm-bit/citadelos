//! Shared state between `cit-bootstrap` and `cit-chroot`.
//!
//! The bootstrap step writes a complete [`InstallConfig`] into the new root at
//! `/etc/citstrap/install.toml` (and a copy in the live cache). `cit-chroot`
//! reads it back, so the second stage does not need to re-parse the spec or
//! repeat the storage answers.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::model::InstallConfig;
use super::storage::StoragePlan;

pub const STATE_VERSION: u32 = 1;
pub const STATE_RELATIVE: &str = "etc/citstrap/install.toml";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallState {
    #[serde(default = "default_version")]
    pub version: u32,
    /// Mount point used on the live system when bootstrapping.
    #[serde(default)]
    pub target: PathBuf,
    /// Live package cache / journal directory.
    #[serde(default)]
    pub cache: PathBuf,
    /// Directory the spec was loaded from, if any.
    #[serde(default)]
    pub spec_dir: Option<PathBuf>,
    /// Set once package extraction has completed.
    #[serde(default)]
    pub bootstrap_complete: bool,
    /// True when bootstrap partitioned/formatted the disk, false for the
    /// already-mounted target mode.
    #[serde(default)]
    pub storage_mode: bool,
    /// Resolved storage plan, persisted so `cit-chroot` (and resumed
    /// dual-boot bootstraps) reuse the exact partitions that were created.
    #[serde(default)]
    pub plan: Option<StoragePlan>,
    pub config: InstallConfig,
}

fn default_version() -> u32 {
    STATE_VERSION
}

impl InstallState {
    pub fn new(
        config: &InstallConfig,
        target: PathBuf,
        cache: PathBuf,
        spec_dir: Option<PathBuf>,
        storage_mode: bool,
    ) -> Self {
        Self {
            version: STATE_VERSION,
            target,
            cache,
            spec_dir,
            bootstrap_complete: true,
            storage_mode,
            plan: None,
            config: config.clone(),
        }
    }

    /// Path of the state file inside a mounted target.
    pub fn path_in(target: &Path) -> PathBuf {
        target.join(STATE_RELATIVE)
    }

    /// Path of the state copy in the live cache.
    pub fn cache_path(cache: &Path) -> PathBuf {
        cache.join("install.toml")
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read install state {}: {e}", path.display()))?;
        let mut state: Self = toml::from_str(&text)
            .map_err(|e| format!("failed to parse install state {}: {e}", path.display()))?;
        if state.version > STATE_VERSION {
            return Err(format!(
                "install state {} uses version {}; this installer understands version {}",
                path.display(),
                state.version,
                STATE_VERSION
            ));
        }
        state.config.dry_run = false;
        state.config.assume_yes = false;
        // The target may have moved since bootstrap (for example when the
        // target was remounted elsewhere); callers set these explicitly.
        Ok(state)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| format!("cannot serialize install state: {e}"))?;
        std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Persist the state both inside the target and in the live cache.
    pub fn save_all(&self, target: &Path, cache: &Path) -> Result<(), String> {
        self.save(&Self::path_in(target))?;
        let _ = self.save(&Self::cache_path(cache));
        Ok(())
    }
}

/// Locate a state file when the caller did not pass `--state`.
pub fn discover(target: &Path, cache: Option<&Path>) -> Option<PathBuf> {
    let candidates = [
        Some(InstallState::path_in(target)),
        cache.map(InstallState::cache_path),
        Some(PathBuf::from("/run/citstrap/install.toml")),
        Some(PathBuf::from("/var/cache/citstrap/install.toml")),
    ];
    candidates.into_iter().flatten().find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_and_restores_skipped_fields() {
        let mut config = InstallConfig::default();
        config.storage.disk = "/dev/vda".to_string();
        config.system.hostname = "testbox".to_string();
        let state = InstallState::new(
            &config,
            PathBuf::from("/mnt"),
            PathBuf::from("/var/cache/citstrap"),
            None,
            true,
        );
        let dir = std::env::temp_dir().join(format!("citstrap-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("install.toml");
        state.save(&path).unwrap();
        let loaded = InstallState::load(&path).unwrap();
        assert_eq!(loaded.config.storage.disk, "/dev/vda");
        assert_eq!(loaded.config.system.hostname, "testbox");
        assert_eq!(loaded.target, PathBuf::from("/mnt"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
