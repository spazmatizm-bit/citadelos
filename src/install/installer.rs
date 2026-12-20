use crate::config::Config;
use crate::fetch;
use crate::hooks::{self, HookContext};
use crate::init::InitSystem;
use crate::registry::{PackageEntry, Registry};
use crate::repo::Package;
use colored::Colorize;
use indicatif::ProgressBar;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Repository format (`arch`, `deb`, `rpm`, …) a package belongs to.
fn repo_type_of(pkg: &Package) -> String {
    if pkg.repo == "citadel/core" {
        return "citpkg".to_string();
    }
    Config::load()
        .repos
        .iter()
        .find(|r| r.name == pkg.repo)
        .map(|r| r.repo_type.clone())
        .unwrap_or_default()
}

fn staging_dir(pkg: &Package) -> PathBuf {
    let n = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let safe_name = pkg.name.replace('/', "_");
    crate::citadel::cache_dir().join(".staging").join(format!(
        "{}-{}-{}",
        safe_name,
        std::process::id(),
        n
    ))
}

fn run_tar(args: &[&str], pkg_path: &str, dest: &str) -> Result<(), String> {
    let output = Command::new("tar")
        .args(args)
        .arg("--no-same-owner")
        .arg("-f")
        .arg(pkg_path)
        .arg("-C")
        .arg(dest)
        .output()
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(())
}

pub struct Installer;

impl Installer {
    pub fn new() -> Self {
        Self
    }

    /// True when the package is already installed into the host filesystem
    /// (or present in the registry as a legacy alt install at `/`).
    pub fn is_installed(&self, pkg: &Package) -> bool {
        Registry::open()
            .latest_packages()
            .get(&pkg.name)
            .map(|entry| entry.alt && entry.path == "/")
            .unwrap_or(false)
    }

    /// Install a package directly into the host filesystem.
    ///
    /// Files are extracted into a staging tree and merged into `/`. Hooks are
    /// kept under `/citadel/alt/<package>` instead of inside the installed
    /// tree, and overwritten host files are backed up so removal can restore
    /// them.
    pub fn install_package_host(
        &self,
        pkg: &Package,
        pb: Option<&ProgressBar>,
        total: Option<std::sync::Arc<std::sync::Mutex<ProgressBar>>>,
        reason: &str,
        progress: Option<&crate::ui::InstallProgress>,
    ) -> Result<(), String> {
        let root = crate::install::alt::host_root();
        if !crate::citadel::is_root() {
            crate::citadel::escalate(&[])?;
        }
        if !root.is_dir() {
            return Err(format!("install root {} does not exist", root.display()));
        }

        let reg = Registry::open();
        let existing = reg
            .latest_packages()
            .get(&pkg.name)
            .cloned()
            .filter(|entry| entry.reason != "removed");

        if let Some(existing) = &existing {
            if !existing.alt {
                return Err(format!(
                    "package '{}' is already installed as a legacy tier package (t{}). \
                     Remove it first: cit remove {}",
                    pkg.name, existing.tier, pkg.name
                ));
            }
            if existing.path != "/" {
                return Err(format!(
                    "package '{}' is already installed at the legacy location {}. \
                     Remove it first: cit remove {}",
                    pkg.name, existing.path, pkg.name
                ));
            }
        }

        let previous = existing;

        let meta = crate::install::alt::meta_dir(&pkg.name);
        fs::create_dir_all(&meta)
            .map_err(|e| format!("Failed to create host metadata dir: {}", e))?;

        let pkg_path = self.download_package(pkg, pb, total)?;

        let discovered = hooks::discover(pkg, &pkg_path);
        let old_version = previous.as_ref().map(|entry| entry.version.clone());
        let ctx = HookContext::new(&pkg.name, &pkg.version, &pkg.repo, 0, &root).alt(true);
        let ctx = match old_version.as_deref() {
            Some(old) => ctx.upgrading(old),
            None => ctx,
        };

        let pre_phase = if old_version.is_some() {
            "pre-upgrade"
        } else {
            "pre-install"
        };
        let post_phase = if old_version.is_some() {
            "post-upgrade"
        } else {
            "post-install"
        };

        let run_hooks = |phase: &str, list: &[hooks::Hook]| -> Result<(), String> {
            match progress {
                Some(ui) => {
                    let mut outcome = Ok(());
                    ui.suspend(|| {
                        outcome = hooks::run_phase_quiet(phase, list, &ctx);
                    });
                    outcome
                }
                None => hooks::run_phase(phase, list, &ctx),
            }
        };

        if let Err(e) = run_hooks(pre_phase, &discovered) {
            let _ = fs::remove_file(&pkg_path);
            return Err(format!("{} hook failed: {}", pre_phase, e));
        }

        // Extract into a private staging directory first, so a failed install
        // never leaves a half-merged tree in the live filesystem.
        let staging = staging_dir(pkg);
        if let Err(e) = fs::create_dir_all(&staging) {
            let _ = fs::remove_file(&pkg_path);
            return Err(format!("Failed to create staging dir: {}", e));
        }
        if repo_type_of(pkg) == "rpm" {
            let _ = fs::remove_dir(&staging);
        }
        if let Err(e) =
            self.extract_package(&pkg_path.to_string_lossy(), &staging.to_string_lossy(), pkg)
        {
            let _ = fs::remove_dir_all(&staging);
            let _ = fs::remove_file(&pkg_path);
            return Err(e);
        }

        let previous_files = if previous.is_some() {
            reg.files_of(&pkg.name)
        } else {
            Vec::new()
        };

        // Keep the old files aside until the merge has fully succeeded.
        let old_backup = if previous_files.is_empty() {
            None
        } else {
            match crate::install::alt::backup_files(&previous_files, &pkg.name, &root) {
                Ok(dir) => Some(dir),
                Err(e) => {
                    let _ = fs::remove_dir_all(&staging);
                    let _ = fs::remove_file(&pkg_path);
                    return Err(format!("Failed to back up old files: {}", e));
                }
            }
        };

        if !previous_files.is_empty() {
            crate::install::alt::remove_recorded(&previous_files, &root, false, false);
        }

        // Tombstone the old file index before the merge records the new paths.
        // If the merge fails the old records are re-appended below.
        if previous.is_some() {
            let _ = reg.remove_package(&pkg.name);
        }

        let merged = crate::install::alt::merge(
            &staging,
            &root,
            &pkg.name,
            &pkg.version,
            &pkg.repo,
            &previous_files,
        );

        let merged = match merged {
            Ok(count) => count,
            Err(e) => {
                if let Some(backup) = &old_backup {
                    let _ = crate::install::alt::restore_files(backup, &previous_files, &root);
                    let _ = fs::remove_dir_all(backup);
                }
                for mut entry in previous_files.clone() {
                    entry.ts = 0;
                    entry.removed = false;
                    let _ = reg.record_file(entry);
                }
                if let Some(prev) = &previous {
                    let _ = reg.record_package(prev.clone());
                }
                let _ = fs::remove_dir_all(&staging);
                let _ = fs::remove_file(&pkg_path);
                return Err(e);
            }
        };

        if let Some(backup) = &old_backup {
            let _ = fs::remove_dir_all(backup);
        }
        let _ = fs::remove_dir_all(&staging);

        // Collect declarative libalpm hooks before the archive goes away.
        let mut post_hooks = discovered.clone();
        post_hooks.extend(hooks::alpm_hooks(
            pkg,
            &repo_type_of(pkg),
            &pkg_path,
            &root,
            true,
            old_version.is_some(),
        ));

        let _ = fs::remove_file(&pkg_path);

        // Files that disappeared in the new version give their original host
        // file back. Paths that still exist keep their recorded backup so a
        // later removal can restore it too.
        if !previous_files.is_empty() {
            let new_files = reg.files_of(&pkg.name);
            let new_paths: std::collections::HashSet<String> =
                new_files.iter().map(|entry| entry.path.clone()).collect();
            let gone: Vec<crate::registry::FileEntry> = previous_files
                .iter()
                .filter(|entry| !new_paths.contains(&entry.path))
                .cloned()
                .collect();
            if !gone.is_empty() {
                crate::install::alt::remove_recorded(&gone, &root, false, true);
            }
        }

        // Persist hooks outside the live tree so removal can still run them.
        let _ = hooks::store(&meta, &discovered);
        crate::pkgmeta::write_dependencies(&meta, &pkg.dependencies);

        let root_str = root.to_string_lossy().to_string();
        let _ = reg.record_package(PackageEntry {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            repo: pkg.repo.clone(),
            tier: 0,
            path: root_str.clone(),
            installed_at: 0,
            reason: reason.to_string(),
            alt: true,
        });

        let _ = reg.journal("install", &pkg.name, &pkg.version, &pkg.repo, 0, &root_str);

        // A package may ship a service unit that landed in the live /etc tree.
        let init = InitSystem::detect();
        let service_dir = init.service_dir();
        if Path::new(service_dir).exists() {
            let _ = init.enable_service(&pkg.name);
        }

        if let Err(e) = run_hooks(post_phase, &post_hooks) {
            eprintln!(
                "  \u{26a0} {} hook for {} failed: {}",
                post_phase, pkg.name, e
            );
            let _ = reg.journal(
                "hook-failed",
                &pkg.name,
                &pkg.version,
                &pkg.repo,
                0,
                &root_str,
            );
        }

        if progress.is_none() {
            println!(
                "  {} merged {} file(s) into {}",
                "\u{2713}".green(),
                merged,
                root.display()
            );
        }

        Ok(())
    }

    /// Download (or copy) a package archive into the cache and verify it.
    ///
    /// The returned file is owned by the caller and must be removed when the
    /// transaction ends.
    fn download_package(
        &self,
        pkg: &Package,
        pb: Option<&ProgressBar>,
        total: Option<std::sync::Arc<std::sync::Mutex<ProgressBar>>>,
    ) -> Result<PathBuf, String> {
        let cache_dir = crate::citadel::cache_dir();
        fs::create_dir_all(&cache_dir).map_err(|e| format!("Failed to create cache dir: {}", e))?;

        let file_id = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let safe_name = crate::citadel::safe_component(&pkg.name)?;
        let pkg_path = cache_dir.join(format!(
            "{}-{}-{}.pkg",
            safe_name.to_string_lossy(),
            std::process::id(),
            file_id
        ));

        // Local repo — copy instead of downloading.
        if pkg.repo == "citadel/core" {
            let local_dir = crate::citadel::core_repo_dir().ok_or_else(|| {
                "local citadel/core repository not found (set CIT_CORE_REPO)".to_string()
            })?;
            let filename = match pkg.filename.as_deref() {
                Some(f) => f.to_string(),
                None => format!("{}-{}.citpkg", pkg.name, pkg.version),
            };
            let src = crate::citadel::safe_join(&local_dir, Path::new(&filename))?;
            if !src.exists() {
                return Err(format!("local package not found: {}", src.display()));
            }
            fs::copy(&src, &pkg_path).map_err(|e| e.to_string())?;
            verify_local_checksum(pkg, &pkg_path)?;
        } else {
            let url = self.get_package_url(pkg)?;
            if let Some(bar) = pb {
                fetch::download_file_with_bar(&url, &pkg_path.to_string_lossy(), bar, total)?;
            } else {
                fetch::download_file(&url, &pkg_path.to_string_lossy(), &pkg.name)?;
            }
            verify_remote_checksum(pkg, &pkg_path)?;
        }

        Ok(pkg_path)
    }

    fn get_package_url(&self, pkg: &Package) -> Result<String, String> {
        // Локальный репо citadel/core
        if pkg.repo == "citadel/core" {
            let local_dir = crate::citadel::core_repo_dir().ok_or_else(|| {
                "local citadel/core repository not found (set CIT_CORE_REPO)".to_string()
            })?;
            let filename = match pkg.filename.as_deref() {
                Some(f) => f.to_string(),
                None => format!("{}-{}.citpkg", pkg.name, pkg.version),
            };
            let path = crate::citadel::safe_join(&local_dir, Path::new(&filename))?;
            if path.exists() {
                return Ok(format!("file://{}", path.display()));
            }
            return Err(format!("local package not found: {}", path.display()));
        }

        let config = Config::load();

        for repo in config.repos {
            if repo.name == pkg.repo {
                return match repo.repo_type.as_str() {
                    "arch" => {
                        let client = reqwest::blocking::Client::builder()
                            .connect_timeout(std::time::Duration::from_secs(15))
                            .timeout(std::time::Duration::from_secs(60))
                            .build()
                            .map_err(|e| e.to_string())?;
                        let candidates = [
                            format!(
                                "{}-{}-{}.pkg.tar.zst",
                                pkg.name,
                                pkg.version,
                                crate::arch::arch()
                            ),
                            format!("{}-{}-any.pkg.tar.zst", pkg.name, pkg.version),
                        ];
                        for filename in &candidates {
                            let url = format!("{}/{}", repo.url, filename);
                            if let Ok(response) = client.head(&url).send() {
                                if response.status().is_success() {
                                    return Ok(url);
                                }
                            }
                        }
                        Err(format!(
                            "No URL found for {}-{} in {}",
                            pkg.name, pkg.version, repo.name
                        ))
                    }
                    "deb" => {
                        let suite = repo.suite.as_deref().unwrap_or("stable");
                        let packages_url = format!(
                            "{}/dists/{}/main/binary-{}/Packages.gz",
                            repo.url,
                            suite,
                            crate::arch::debian()
                        );

                        let client = reqwest::blocking::Client::builder()
                            .connect_timeout(std::time::Duration::from_secs(30))
                            .timeout(std::time::Duration::from_secs(600))
                            .build()
                            .map_err(|e| e.to_string())?;
                        let response = client
                            .get(&packages_url)
                            .send()
                            .map_err(|e| format!("Failed to fetch packages: {}", e))?;

                        if !response.status().is_success() {
                            return Err("Failed to fetch Packages.gz".to_string());
                        }

                        use flate2::read::GzDecoder;
                        use std::io::{BufRead, BufReader};

                        // Stream the index instead of buffering it in memory.
                        let gz = GzDecoder::new(response);
                        let reader = BufReader::new(gz);

                        let mut current_pkg = String::new();
                        let mut current_version = String::new();
                        let mut current_filename = String::new();
                        let mut in_pkg = false;
                        let mut found = false;

                        for line in reader.lines() {
                            let line = line.map_err(|e| e.to_string())?;
                            let line = line.trim_end_matches('\r');

                            if line.is_empty() {
                                if in_pkg
                                    && current_pkg == pkg.name
                                    && current_version == pkg.version
                                {
                                    found = true;
                                    break;
                                }
                                current_pkg.clear();
                                current_version.clear();
                                current_filename.clear();
                                in_pkg = false;
                                continue;
                            }

                            if let Some(v) = line.strip_prefix("Package: ") {
                                current_pkg = v.to_string();
                                in_pkg = true;
                            } else if let Some(v) = line.strip_prefix("Version: ") {
                                current_version = v.to_string();
                            } else if let Some(v) = line.strip_prefix("Filename: ") {
                                current_filename = v.to_string();
                            }
                        }

                        if found && !current_filename.is_empty() {
                            Ok(format!("{}/{}", repo.url, current_filename))
                        } else {
                            let first_letter = pkg.name.chars().next().unwrap_or('a').to_string();
                            let version_clean = pkg.version.replace(':', "");
                            let filename = format!(
                                "{}_{}_{}.deb",
                                pkg.name,
                                version_clean,
                                crate::arch::debian()
                            );
                            Ok(format!(
                                "{}/pool/main/{}/{}/{}",
                                repo.url, first_letter, pkg.name, filename
                            ))
                        }
                    }
                    "xbps" => {
                        let filename = pkg.filename.clone().unwrap_or_else(|| {
                            format!("{}-{}.{}.xbps", pkg.name, pkg.version, crate::arch::xbps())
                        });
                        Ok(format!("{}/{}", repo.url, filename))
                    }
                    "apk" => {
                        let filename = pkg
                            .filename
                            .clone()
                            .unwrap_or_else(|| format!("{}-{}.apk", pkg.name, pkg.version));
                        Ok(format!("{}/{}", repo.url, filename))
                    }
                    "rpm" => {
                        let filename = pkg.filename.as_deref().ok_or_else(|| {
                            format!(
                                "No filename for {}-{} (RPM needs primary.xml parse)",
                                pkg.name, pkg.version
                            )
                        })?;
                        Ok(format!("{}/{}", repo.url, filename))
                    }
                    _ => Err(format!("Unsupported repo type: {}", repo.repo_type)),
                };
            }
        }

        Err(format!("Repository {} not found", pkg.repo))
    }

    fn extract_package(&self, pkg_path: &str, dest: &str, pkg: &Package) -> Result<(), String> {
        // Локальный .citpkg
        if pkg.repo == "citadel/core" {
            return crate::citpkg::extract::extract_citpkg(pkg_path, dest);
        }

        let config = Config::load();

        for repo in config.repos {
            if repo.name == pkg.repo {
                return match repo.repo_type.as_str() {
                    "arch" => self.extract_arch(pkg_path, dest),
                    "deb" => self.extract_deb(pkg_path, dest),
                    "xbps" => self.extract_xbps(pkg_path, dest),
                    "apk" => self.extract_apk(pkg_path, dest),
                    "rpm" => self.extract_rpm(pkg_path, dest),
                    _ => Err("Unsupported package format".to_string()),
                };
            }
        }

        Err("Repository not found".to_string())
    }

    fn extract_arch(&self, pkg_path: &str, dest: &str) -> Result<(), String> {
        run_tar(&["-x"], pkg_path, dest)
    }

    fn extract_deb(&self, pkg_path: &str, dest: &str) -> Result<(), String> {
        let id = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_dir = std::env::temp_dir().join(format!("cit-deb-{}-{}", std::process::id(), id));
        fs::create_dir_all(&tmp_dir).map_err(|e| format!("Failed to create tmp dir: {}", e))?;

        let result = (|| -> Result<(), String> {
            let output = Command::new("ar")
                .args(["x", pkg_path])
                .current_dir(&tmp_dir)
                .output()
                .map_err(|e| format!("ar failed: {}", e))?;

            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
            }

            for entry in fs::read_dir(&tmp_dir).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let name = match entry.file_name().to_str() {
                    Some(name) if name.starts_with("data.tar.") => name.to_string(),
                    _ => continue,
                };

                let output = Command::new("tar")
                    .args(["--no-same-owner", "-xf", &name, "-C", dest])
                    .current_dir(&tmp_dir)
                    .output()
                    .map_err(|e| format!("tar failed: {}", e))?;

                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
                }
                return Ok(());
            }

            Err("data.tar.* not found in .deb".to_string())
        })();

        let _ = fs::remove_dir_all(&tmp_dir);
        result
    }

    fn extract_rpm(&self, pkg_path: &str, dest: &str) -> Result<(), String> {
        let package =
            rpm::Package::open(pkg_path).map_err(|e| format!("Failed to open RPM: {}", e))?;
        package
            .extract(dest)
            .map_err(|e| format!("Failed to extract RPM: {}", e))?;
        Ok(())
    }

    fn extract_xbps(&self, pkg_path: &str, dest: &str) -> Result<(), String> {
        run_tar(&["-x"], pkg_path, dest)
    }

    fn extract_apk(&self, pkg_path: &str, dest: &str) -> Result<(), String> {
        run_tar(&["-xz"], pkg_path, dest)
    }
}

/// Verify a locally built `.citpkg` against the checksum in `index.toml`.
///
/// Older indexes do not always carry `sha256`; in that case the check is skipped.
fn verify_local_checksum(pkg: &Package, path: &Path) -> Result<(), String> {
    if pkg.repo != "citadel/core" {
        return Ok(());
    }

    let index = crate::repo::load_local_index();
    let Some(entry) = index.find(&pkg.name) else {
        return Ok(());
    };
    if entry.sha256.trim().is_empty() {
        return Ok(());
    }

    let expected = entry.sha256.trim().to_ascii_lowercase();
    let expected = if expected.starts_with("sha256:") {
        expected
    } else {
        format!("sha256:{}", expected)
    };
    let actual = Registry::hash_file(path)?;

    if actual != expected {
        let _ = fs::remove_file(path);
        return Err(format!(
            "checksum mismatch for {} (expected {}, got {})",
            pkg.name, expected, actual
        ));
    }
    Ok(())
}

/// Verify a downloaded package against the checksum advertised by the
/// repository index. Repositories that do not publish one are accepted as-is
/// (the registry still hashes every installed file).
fn verify_remote_checksum(pkg: &Package, path: &Path) -> Result<(), String> {
    let Some(expected) = pkg.sha256.as_deref() else {
        return Ok(());
    };
    let expected = expected
        .trim()
        .trim_start_matches("sha256:")
        .to_ascii_lowercase();
    if expected.is_empty() {
        return Ok(());
    }

    let actual = Registry::hash_file(path)?;
    let actual = actual.trim_start_matches("sha256:");

    if actual != expected {
        let _ = fs::remove_file(path);
        return Err(format!(
            "checksum mismatch for {} (expected sha256:{}, got sha256:{})",
            pkg.name, expected, actual
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cit-installer-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn demo_pkg(repo: &str) -> Package {
        Package {
            name: "demo".to_string(),
            version: "1.0-1".to_string(),
            repo: repo.to_string(),
            size: None,
            license: None,
            dependencies: Vec::new(),
            provides: Vec::new(),
            filename: None,
            sha256: None,
            groups: Vec::new(),
            conflicts: Vec::new(),
        }
    }

    #[test]
    fn checksum_verification_accepts_and_rejects() {
        let base = temp_dir("checksum");
        let file = base.join("pkg");
        fs::write(&file, b"hello").unwrap();

        let expected = Registry::hash_file(&file).unwrap();
        let digest = expected.trim_start_matches("sha256:").to_string();

        let mut pkg = demo_pkg("test/repo");
        pkg.sha256 = Some(digest);
        assert!(verify_remote_checksum(&pkg, &file).is_ok());

        let mut bad = demo_pkg("test/repo");
        bad.sha256 = Some("deadbeef".to_string());
        assert!(verify_remote_checksum(&bad, &file).is_err());
        assert!(!file.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
