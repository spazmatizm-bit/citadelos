use colored::Colorize;
use indicatif::{ProgressBar, ProgressStyle};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProgressMode {
    Normal,
    Quiet,
}

/// Serial install progress.
///
/// Packages are installed one at a time, so there is only ever one active
/// progress bar. The bar fills as the current package downloads and is cleared
/// before the concise completion line is printed. Keeping a single bar avoids
/// the redraw races and interleaved output that a list of parallel bars caused.
pub struct InstallProgress {
    total_bar: Arc<Mutex<ProgressBar>>,
    names: Vec<String>,
    sizes: Vec<u64>,
    active: Mutex<Option<ProgressBar>>,
    mode: ProgressMode,
    output: Mutex<()>,
}

impl InstallProgress {
    pub fn new(packages: &[(String, u64)], mode: ProgressMode) -> Self {
        let total_bytes: u64 = packages.iter().map(|(_, s)| *s).sum();
        let total_bar = ProgressBar::hidden();
        total_bar.set_length(total_bytes);

        Self {
            total_bar: Arc::new(Mutex::new(total_bar)),
            names: packages.iter().map(|(name, _)| name.clone()).collect(),
            sizes: packages.iter().map(|(_, size)| *size).collect(),
            active: Mutex::new(None),
            mode,
            output: Mutex::new(()),
        }
    }

    fn style() -> ProgressStyle {
        ProgressStyle::with_template("  {msg:34} [{bar:20}] {percent:>3}%  {bytes_per_sec}")
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .progress_chars("=>-")
    }

    pub fn start_package(&self, idx: usize) {
        if self.mode == ProgressMode::Quiet {
            return;
        }
        let Some(name) = self.names.get(idx) else {
            return;
        };

        let size = self.sizes.get(idx).copied().unwrap_or(0).max(1);
        let bar = ProgressBar::new(size);
        bar.set_style(Self::style());
        bar.set_message(name.clone());

        let mut active = self.active.lock().unwrap();
        if let Some(previous) = active.take() {
            previous.finish_and_clear();
        }
        *active = Some(bar);
    }

    pub fn finish_package(&self, idx: usize) {
        if self.mode == ProgressMode::Quiet {
            return;
        }
        let Some(name) = self.names.get(idx) else {
            return;
        };

        let bar = self.active.lock().unwrap().take();
        let Some(bar) = bar else {
            return;
        };
        bar.finish_and_clear();

        let _guard = self.output.lock().unwrap();
        println!("  {} {} ... done", "✓".green().bold(), name);
    }

    pub fn fail_package(&self, idx: usize) {
        if self.mode == ProgressMode::Quiet {
            return;
        }
        let Some(name) = self.names.get(idx) else {
            return;
        };

        let bar = self.active.lock().unwrap().take();
        if let Some(bar) = bar {
            bar.finish_and_clear();
        }

        let _guard = self.output.lock().unwrap();
        println!("  {} {} ... failed", "✗".red().bold(), name);
    }

    pub fn bar(&self, _idx: usize) -> Option<ProgressBar> {
        if self.mode == ProgressMode::Quiet {
            return None;
        }
        self.active.lock().unwrap().clone()
    }

    pub fn total_bar(&self) -> Arc<Mutex<ProgressBar>> {
        Arc::clone(&self.total_bar)
    }

    pub fn suspend<F: FnOnce()>(&self, f: F) {
        let bar = self.active.lock().unwrap().clone();
        match bar {
            Some(bar) => bar.suspend(f),
            None => f(),
        }
    }

    pub fn finish_all(&self) {
        if let Some(bar) = self.active.lock().unwrap().take() {
            bar.finish_and_clear();
        }
        if let Ok(t) = self.total_bar.lock() {
            t.finish();
        }
    }

    pub fn clear(&self) {
        if let Some(bar) = self.active.lock().unwrap().take() {
            bar.finish_and_clear();
        }
    }
}
