//! Install journal: a human-readable log plus resumable step checkpoints.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    Preflight,
    Partition,
    Format,
    Mount,
    Download,
    Extract,
    Configure,
    Users,
    Initramfs,
    Bootloader,
    Services,
    Finish,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Preflight => "preflight",
            Step::Partition => "partition",
            Step::Format => "format",
            Step::Mount => "mount",
            Step::Download => "download",
            Step::Extract => "extract",
            Step::Configure => "configure",
            Step::Users => "users",
            Step::Initramfs => "initramfs",
            Step::Bootloader => "bootloader",
            Step::Services => "services",
            Step::Finish => "finish",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Step::Preflight => "Preflight",
            Step::Partition => "Partitioning",
            Step::Format => "Formatting",
            Step::Mount => "Mounting",
            Step::Download => "Downloading packages",
            Step::Extract => "Installing packages",
            Step::Configure => "Configuring system",
            Step::Users => "Creating users",
            Step::Initramfs => "Building initramfs",
            Step::Bootloader => "Installing bootloader",
            Step::Services => "Enabling services",
            Step::Finish => "Finishing",
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    version: u32,
    disk: String,
    completed: BTreeSet<Step>,
}

#[derive(Debug)]
pub struct Journal {
    log_path: PathBuf,
    state_path: PathBuf,
    state: State,
    resume: bool,
}

impl Journal {
    pub fn open(
        log_path: &Path,
        state_path: &Path,
        disk: &str,
        resume: bool,
    ) -> Result<Self, String> {
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent).ok();
        }
        if let Some(parent) = state_path.parent() {
            fs::create_dir_all(parent).ok();
        }

        let mut state = if resume && state_path.is_file() {
            fs::read_to_string(state_path)
                .ok()
                .and_then(|text| serde_json::from_str::<State>(&text).ok())
                .unwrap_or_default()
        } else {
            State::default()
        };

        // A journal from another disk must never be reused.
        if resume && !state.disk.is_empty() && state.disk != disk {
            return Err(format!(
                "the resume journal belongs to {} but this install targets {}",
                state.disk, disk
            ));
        }
        state.version = 1;
        state.disk = disk.to_string();
        if !resume {
            state.completed.clear();
        }

        let journal = Self {
            log_path: log_path.to_path_buf(),
            state_path: state_path.to_path_buf(),
            state,
            resume,
        };
        journal.save_state()?;
        journal.log(format!(
            "=== citstrap {} on {} ===",
            if resume { "resume" } else { "install" },
            disk
        ));
        Ok(journal)
    }

    pub fn log(&self, message: impl AsRef<str>) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let _ = writeln!(file, "[{timestamp}] {}", message.as_ref());
        }
    }

    pub fn error(&self, message: impl AsRef<str>) {
        self.log(format!("ERROR: {}", message.as_ref()));
    }

    pub fn is_complete(&self, step: Step) -> bool {
        self.resume && self.state.completed.contains(&step)
    }

    pub fn complete(&mut self, step: Step) -> Result<(), String> {
        self.state.completed.insert(step);
        self.log(format!("done: {}", step.as_str()));
        self.save_state()
    }

    pub fn completed(&self) -> &BTreeSet<Step> {
        &self.state.completed
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    fn save_state(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&self.state).map_err(|e| e.to_string())?;
        let tmp = self.state_path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &self.state_path)
            .map_err(|e| format!("cannot replace {}: {e}", self.state_path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_steps_survive_a_resume() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("install.log");
        let state = dir.path().join("state.json");

        let mut journal = Journal::open(&log, &state, "/dev/vda", false).unwrap();
        journal.complete(Step::Partition).unwrap();
        journal.complete(Step::Format).unwrap();
        drop(journal);

        let journal = Journal::open(&log, &state, "/dev/vda", true).unwrap();
        assert!(journal.is_complete(Step::Partition));
        assert!(journal.is_complete(Step::Format));
        assert!(!journal.is_complete(Step::Mount));
    }

    #[test]
    fn a_journal_for_another_disk_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("install.log");
        let state = dir.path().join("state.json");
        let journal = Journal::open(&log, &state, "/dev/vda", false).unwrap();
        drop(journal);
        assert!(Journal::open(&log, &state, "/dev/vdb", true).is_err());
    }

    #[test]
    fn a_fresh_install_clears_old_checkpoints() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("install.log");
        let state = dir.path().join("state.json");
        let mut journal = Journal::open(&log, &state, "/dev/vda", false).unwrap();
        journal.complete(Step::Partition).unwrap();
        drop(journal);
        let journal = Journal::open(&log, &state, "/dev/vda", false).unwrap();
        assert!(!journal.is_complete(Step::Partition));
    }
}
