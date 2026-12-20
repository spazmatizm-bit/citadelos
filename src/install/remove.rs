use crate::registry::Registry;
use colored::*;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(crate) struct InstalledPkg {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) repo: String,
    pub(crate) path: PathBuf,
    pub(crate) tier: u8,
    pub(crate) alt: bool,
}

impl InstalledPkg {
    /// Directory holding CIT dependency/hook metadata for this package.
    fn meta_path(&self) -> PathBuf {
        if self.alt {
            crate::install::alt::meta_dir_for(&self.name, &self.path.to_string_lossy())
        } else {
            self.path.clone()
        }
    }
}

/// True when `path` looks like an installed package root.
pub(crate) fn is_package_dir(path: &Path) -> bool {
    path.join(".cit-installed").exists()
        || path.join("CITPKG").exists()
        || path.join(".PKGINFO").exists()
        || path.join("DEBIAN/control").exists()
        || path.join("usr/bin").exists()
        || path.join("bin").exists()
}

fn push_package(path: &Path, repo: String, tier: u8, out: &mut Vec<InstalledPkg>) {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
        return;
    };
    if name.starts_with('.') {
        return;
    }
    let skip = ["usr", "bin", "lib", "lib64", "etc", "var", "opt", "sbin"];
    if skip.contains(&name.as_str()) {
        return;
    }
    let version = crate::pkgmeta::installed_version(path).unwrap_or_else(|| "?".to_string());
    out.push(InstalledPkg {
        name,
        version,
        repo,
        path: path.to_path_buf(),
        tier,
        alt: false,
    });
}

fn scan_tier_root(base: &Path, tier: u8, out: &mut Vec<InstalledPkg>) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };

    for entry in entries.flatten() {
        let distro_path = entry.path();
        if !distro_path.is_dir() {
            continue;
        }
        let distro = entry.file_name().to_string_lossy().to_string();
        if distro.starts_with('.') {
            continue;
        }

        if distro == "local" {
            if let Ok(pkg_entries) = fs::read_dir(&distro_path) {
                for pkg_entry in pkg_entries.flatten() {
                    let pkg_path = pkg_entry.path();
                    if pkg_path.is_dir() && is_package_dir(&pkg_path) {
                        push_package(&pkg_path, "local".to_string(), tier, out);
                    }
                }
            }
            continue;
        }

        let Ok(repo_entries) = fs::read_dir(&distro_path) else {
            continue;
        };
        for repo_entry in repo_entries.flatten() {
            let repo_path = repo_entry.path();
            if !repo_path.is_dir() {
                continue;
            }
            let repo = repo_entry.file_name().to_string_lossy().to_string();
            if repo.starts_with('.') {
                continue;
            }
            let repo_full = format!("{}/{}", distro, repo);
            let Ok(pkg_entries) = fs::read_dir(&repo_path) else {
                continue;
            };
            for pkg_entry in pkg_entries.flatten() {
                let pkg_path = pkg_entry.path();
                if pkg_path.is_dir() && is_package_dir(&pkg_path) {
                    push_package(&pkg_path, repo_full.clone(), tier, out);
                }
            }
        }
    }
}

pub(crate) fn find_installed() -> Vec<InstalledPkg> {
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    let mut result = Vec::new();

    // Tiers 4 and 5 are scoped per user.
    for tier in [4u8, 5] {
        let base = PathBuf::from(format!("/citadel/t{}/{}", tier, user));
        if base.exists() {
            scan_tier_root(&base, tier, &mut result);
        }
    }

    // Tiers 1–3 are system-wide.
    for tier in 1..=3u8 {
        let base = PathBuf::from(format!("/citadel/t{}", tier));
        if base.exists() {
            scan_tier_root(&base, tier, &mut result);
        }
    }

    // `--alt` packages have no /citadel tree; only the registry knows them.
    let reg = Registry::open();
    for entry in reg.installed_packages() {
        if !entry.alt {
            continue;
        }
        result.push(InstalledPkg {
            name: entry.name,
            version: entry.version,
            repo: entry.repo,
            path: PathBuf::from(entry.path),
            tier: entry.tier,
            alt: true,
        });
    }

    result
}

/// Directories where CIT exposes launcher scripts.
fn launcher_dirs() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    vec![
        PathBuf::from("/usr/bin"),
        PathBuf::from(home).join(".local/bin"),
    ]
}

fn small_file_contents(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > 64 * 1024 {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut content = String::new();
    file.take(64 * 1024).read_to_string(&mut content).ok()?;
    Some(content)
}

/// Remove launchers (scoped scripts) and legacy symlinks that point at this
/// package. Works across old and new installations in both `/usr/bin` and
/// `~/.local/bin`.
pub(crate) fn remove_launchers(pkg_path: &Path) {
    remove_launchers_in(&launcher_dirs(), pkg_path);
}

fn remove_launchers_in(dirs: &[PathBuf], pkg_path: &Path) {
    let pkg_str = pkg_path.to_string_lossy().to_string();

    for bin_dir in dirs {
        let Ok(entries) = fs::read_dir(bin_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let link_path = entry.path();
            if let Ok(target) = fs::read_link(&link_path) {
                if target.starts_with(pkg_path) {
                    let _ = fs::remove_file(&link_path);
                }
                continue;
            }

            // New-style launcher: a tiny shell script referencing the package.
            // Ignore large binaries so scanning /usr/bin remains cheap.
            if let Some(content) = small_file_contents(&link_path) {
                if content.starts_with("#!/bin/sh")
                    && content.contains("Generated by CIT")
                    && content.contains(&pkg_str)
                {
                    let _ = fs::remove_file(&link_path);
                }
            }
        }
    }
}

/// Every real directory under `root`, including `root` itself.
fn collect_dirs(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    out.push(path.clone());
                    walk(&path, out);
                }
            }
        }
    }

    let mut dirs = Vec::new();
    if root.is_dir() {
        dirs.push(root.to_path_buf());
        walk(root, &mut dirs);
    }
    dirs
}

fn remove_one(pkg: &InstalledPkg) -> Result<usize, String> {
    if pkg.alt {
        return remove_alt(pkg);
    }

    let reg = Registry::open();
    let launcher_dirs = launcher_dirs();

    // Remember the directory skeleton: `pkg_postrm` hooks often touch paths
    // under $ROOT that existed before removal.
    let dirs = collect_dirs(&pkg.path);

    // Run package-provided pre-remove hooks while the files still exist.
    let stored = crate::hooks::load_stored(&pkg.path);
    let ctx =
        crate::hooks::HookContext::new(&pkg.name, &pkg.version, &pkg.repo, pkg.tier, &pkg.path);
    if let Err(e) = crate::hooks::run_phase("pre-remove", &stored, &ctx) {
        return Err(format!("pre-remove hook failed: {}", e));
    }

    let files = reg.files_of(&pkg.name);
    let mut removed_files = 0;
    for entry in &files {
        let path = std::path::Path::new(&entry.path);
        let external = !path.starts_with(&pkg.path);
        let is_launcher = external
            && launcher_dirs
                .iter()
                .any(|bin_dir| path.starts_with(bin_dir));
        if (entry.is_symlink || is_launcher) && (path.exists() || path.symlink_metadata().is_ok()) {
            let _ = fs::remove_file(path);
            removed_files += 1;
        }
    }

    remove_launchers(&pkg.path);

    if pkg.path.exists() {
        fs::remove_dir_all(&pkg.path).map_err(|e| e.to_string())?;
    }

    let _ = reg.journal(
        "remove",
        &pkg.name,
        &pkg.version,
        &pkg.repo,
        pkg.tier,
        &pkg.path.to_string_lossy(),
    );

    // Tombstone both the file index and the package index. Without the second
    // tombstone `autoremove`/`doctor` keep seeing a removed package as installed.
    let _ = reg.remove_package(&pkg.name);
    let _ = reg.record_package_removed(&crate::registry::PackageEntry {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        repo: pkg.repo.clone(),
        tier: pkg.tier,
        path: pkg.path.to_string_lossy().to_string(),
        installed_at: 0,
        reason: "explicit".to_string(),
        alt: pkg.alt,
    });

    let _ = removed_files;

    // Post-remove hooks run once the package directory is gone.  Recreate the
    // old directory skeleton (empty) so a script that writes under $ROOT does
    // not fail, then drop it again.
    for dir in &dirs {
        let _ = fs::create_dir_all(dir);
    }
    if let Err(e) = crate::hooks::run_phase("post-remove", &stored, &ctx) {
        eprintln!("  \u{26a0} post-remove hook for {} failed: {}", pkg.name, e);
    }
    let _ = fs::remove_dir_all(&pkg.path);

    if let Some(repo_dir) = pkg.path.parent() {
        // Package-manager compatibility state (alternatives, diversions,
        // debconf values) belongs to the removed tree. Alt installs keep their
        // state in the system registry, so only clean up tier state here.
        let compat_state = repo_dir.join(".cit-compat").join(&pkg.name);
        let _ = fs::remove_dir_all(compat_state);
        let _ = fs::remove_dir(repo_dir.join(".cit-compat"));

        if let Ok(entries) = fs::read_dir(repo_dir) {
            if entries.count() == 0 {
                let _ = fs::remove_dir(repo_dir);
            }
        }
    }
    Ok(0)
}

/// Remove an `--alt` package by deleting only the files recorded in the
/// registry. The live root (`/` or `~/.local`) is never removed recursively.
///
/// Returns how many host files were restored from backups.
fn remove_alt(pkg: &InstalledPkg) -> Result<usize, String> {
    let reg = Registry::open();
    let meta = crate::install::alt::meta_dir_for(&pkg.name, &pkg.path.to_string_lossy());
    let stored = crate::hooks::load_stored(&meta);
    let ctx =
        crate::hooks::HookContext::new(&pkg.name, &pkg.version, &pkg.repo, pkg.tier, &pkg.path)
            .alt(true);

    if let Err(e) = crate::hooks::run_phase("pre-remove", &stored, &ctx) {
        return Err(format!("pre-remove hook failed: {}", e));
    }

    let files = reg.files_of(&pkg.name);
    let restored = files
        .iter()
        .filter(|entry| {
            entry
                .backup_path
                .as_deref()
                .map(|backup| Path::new(backup).symlink_metadata().is_ok())
                .unwrap_or(false)
        })
        .count();
    crate::install::alt::remove_recorded(&files, &pkg.path, pkg.path != Path::new("/"), true);

    let _ = reg.journal(
        "remove",
        &pkg.name,
        &pkg.version,
        &pkg.repo,
        pkg.tier,
        &pkg.path.to_string_lossy(),
    );

    let _ = reg.remove_package(&pkg.name);
    let _ = reg.record_package_removed(&crate::registry::PackageEntry {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        repo: pkg.repo.clone(),
        tier: pkg.tier,
        path: pkg.path.to_string_lossy().to_string(),
        installed_at: 0,
        reason: "explicit".to_string(),
        alt: true,
    });

    // Hooks and host-install metadata live outside the installed tree.
    let _ = fs::remove_dir_all(&meta);
    if let Some(parent) = meta.parent() {
        if parent != crate::citadel::root().join("alt") {
            let _ = fs::remove_dir(parent);
        }
    }

    if let Err(e) = crate::hooks::run_phase("post-remove", &stored, &ctx) {
        eprintln!("  \u{26a0} post-remove hook for {} failed: {}", pkg.name, e);
    }

    Ok(restored)
}

/// Remove a package identified by its registry entry, running hooks exactly
/// like an interactive `cit remove`. Used by autoremove.
pub fn remove_entry(entry: &crate::registry::PackageEntry) -> Result<(), String> {
    let pkg = InstalledPkg {
        name: entry.name.clone(),
        version: entry.version.clone(),
        repo: entry.repo.clone(),
        path: PathBuf::from(&entry.path),
        tier: entry.tier,
        alt: entry.alt,
    };
    remove_one(&pkg).map(|_| ())
}

pub fn remove_package(pkgname: &str, force_flag: bool, noconfirm: bool, no_deps: bool) {
    let force = force_flag;

    let reg = Registry::open();
    if let Some(tier) = reg.is_essential(pkgname) {
        if !force {
            eprintln!();
            let _ = tier;
            eprintln!(
                "{} package '{}' is essential",
                "error:".red().bold(),
                pkgname.cyan()
            );
            eprintln!("       removing it may break your system.");
            eprintln!("       use {} to override.", "--force".yellow().bold());
            return;
        }
    }

    let all = find_installed();

    if all.is_empty() {
        println!("{}", "No packages installed".red());
        return;
    }

    let matches: Vec<&InstalledPkg> = all.iter().filter(|p| p.name == pkgname).collect();

    if matches.is_empty() {
        eprintln!(
            "{} package '{}' is not installed",
            "error:".red().bold(),
            pkgname
        );
        return;
    }

    let preselected = std::env::var("CIT_REMOVE_TARGET").ok();
    let selected = preselected.as_deref().and_then(|value| {
        let mut parts = value.split('|');
        let name = parts.next()?;
        let tier = parts.next()?.parse::<u8>().ok()?;
        let alt = parts.next()? == "true";
        matches
            .iter()
            .find(|p| p.name == name && p.tier == tier && p.alt == alt)
            .copied()
    });

    let target = if let Some(found) = selected {
        found
    } else if matches.len() > 1 {
        println!();
        println!("{}", ":: Found multiple copies:".bold());
        println!();
        for (i, p) in matches.iter().enumerate() {
            let location = if p.alt && p.path == Path::new("/") {
                "host".to_string()
            } else if p.alt {
                format!("legacy alt ({})", p.path.display())
            } else {
                format!("legacy t{}", p.tier)
            };
            println!(
                "   {}) {} {} ({})  {}",
                i + 1,
                p.name.cyan(),
                p.version.green(),
                p.repo.yellow(),
                location.dimmed()
            );
        }
        print!("\nSelect a copy (default=1): ");
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        let n = input.trim().parse::<usize>().unwrap_or(1);
        let idx = if n < 1 || n > matches.len() { 0 } else { n - 1 };
        matches[idx]
    } else {
        matches[0]
    };

    // Only auto-installed, non-essential dependencies may be removed along with
    // the target. Explicitly installed dependencies are left alone.
    let mut latest: std::collections::HashMap<String, crate::registry::PackageEntry> =
        std::collections::HashMap::new();
    for p in reg.read_packages() {
        if p.reason == "removed" {
            continue;
        }
        latest
            .entry(p.name.clone())
            .and_modify(|e| {
                if p.installed_at > e.installed_at {
                    *e = p.clone();
                }
            })
            .or_insert(p);
    }
    let auto_names: std::collections::HashSet<String> = latest
        .values()
        .filter(|p| p.reason == "auto")
        .map(|p| p.name.clone())
        .collect();
    let essential_names: std::collections::HashSet<String> = reg
        .list_essential()
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    let mut to_remove: Vec<InstalledPkg> = vec![target.clone()];

    if !no_deps {
        let deps = crate::pkgmeta::read_dependencies(&target.meta_path());
        for dep_name in &deps {
            if !auto_names.contains(dep_name) || essential_names.contains(dep_name) {
                continue;
            }

            let mut still_needed = false;
            for other in &all {
                if other.name == target.name {
                    continue;
                }
                if other.name == *dep_name {
                    continue;
                }
                let other_deps = crate::pkgmeta::read_dependencies(&other.meta_path());
                if other_deps.iter().any(|d| d == dep_name) {
                    still_needed = true;
                    break;
                }
            }
            if still_needed {
                continue;
            }

            if let Some(dep_pkg) = all.iter().find(|p| p.name == *dep_name) {
                if !to_remove.iter().any(|p| p.name == dep_pkg.name) {
                    to_remove.push(dep_pkg.clone());
                }
            }
        }
    }

    let mut dependents: Vec<&InstalledPkg> = Vec::new();
    for other in &all {
        if other.name == target.name {
            continue;
        }
        let deps = crate::pkgmeta::read_dependencies(&other.meta_path());
        if deps.iter().any(|d| d == &target.name) {
            dependents.push(other);
        }
    }

    // Host-merged packages live in root-owned filesystems. Ask for sudo
    // instead of failing with permission errors.
    if !crate::citadel::is_root() {
        let selection = format!("{}|{}|{}", target.name, target.tier, target.alt);
        if let Err(e) = crate::citadel::escalate(&[("CIT_REMOVE_TARGET", selection)]) {
            eprintln!("{} {}", "error:".red().bold(), e);
            return;
        }
    }

    println!();
    println!(
        "{} {} {} ({})",
        "::".blue().bold(),
        target.name.cyan().bold(),
        target.version.green(),
        target.repo.yellow()
    );
    let location = if target.alt && target.path == Path::new("/") {
        "host filesystem (/)".to_string()
    } else if target.alt {
        format!("legacy alt ({})", target.path.display())
    } else {
        format!("legacy t{}", target.tier)
    };
    println!("   {:<12} {}", "Mode".bold(), location);

    println!();
    println!("   {}:", "Will remove".bold());
    for p in &to_remove {
        let kind = if p.name == target.name {
            "package"
        } else {
            "dependency"
        };
        println!(
            "     {} {}  {}",
            p.name.cyan(),
            p.version.green(),
            format!("({})", kind).dimmed()
        );
    }

    if !dependents.is_empty() {
        println!();
        println!(
            "   {} The following packages depend on {}:",
            "⚠".yellow().bold(),
            target.name.cyan()
        );
        for p in &dependents {
            println!("     - {} {}", p.name.cyan(), p.version.green());
        }
    }

    if !noconfirm {
        println!();
        let noun = if to_remove.len() == 1 {
            "package"
        } else {
            "packages"
        };
        print!(
            "{} ",
            format!(":: Remove {} {}? [Y/n]", to_remove.len(), noun).bold()
        );
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        let ans = input.trim().to_lowercase();
        if ans == "n" || ans == "no" {
            println!("{}", "Cancelled.".yellow());
            return;
        }
    }

    let noun = if to_remove.len() == 1 {
        "package"
    } else {
        "packages"
    };
    println!();
    println!(
        "{}",
        format!(":: Removing {} {}...", to_remove.len(), noun).bold()
    );
    println!();

    let name_w = to_remove
        .iter()
        .map(|p| p.name.len())
        .max()
        .unwrap_or(10)
        .max(10);
    let ver_w = to_remove
        .iter()
        .map(|p| p.version.len())
        .max()
        .unwrap_or(7)
        .max(7);

    let mut removed = 0usize;
    for p in &to_remove {
        print!(
            " {:<name_w$}  {:<ver_w$}  ... ",
            p.name.cyan(),
            p.version.green(),
            name_w = name_w,
            ver_w = ver_w
        );
        std::io::stdout().flush().unwrap();

        match remove_one(p) {
            Ok(restored) => {
                println!("{}", "done".green());
                if restored > 0 {
                    println!(
                        "   {} restored {} overwritten host file(s)",
                        "\u{21ba}".cyan(),
                        restored
                    );
                }
                removed += 1;
            }
            Err(e) => {
                println!("{}", format!("failed: {}", e).red());
            }
        }
    }

    println!();
    if removed == to_remove.len() {
        let noun = if removed == 1 { "package" } else { "packages" };
        println!("{} Removed {} {}.", "✓".green().bold(), removed, noun);
    } else {
        println!(
            "{} Removed {} of {} packages.",
            "⚠".yellow().bold(),
            removed,
            to_remove.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_launchers_from_system_and_user_dirs() {
        let root = std::env::temp_dir().join(format!(
            "cit-remove-launchers-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let usr_bin = root.join("usr-bin");
        let local_bin = root.join("local-bin");
        fs::create_dir_all(&usr_bin).unwrap();
        fs::create_dir_all(&local_bin).unwrap();

        let pkg = PathBuf::from("/citadel/t3/arch/extra/demo");
        let launcher = format!(
            "#!/bin/sh\n# Generated by CIT for demo-1.0. Do not edit.\nexec '{}/usr/bin/demo' \"$@\"\n",
            pkg.display()
        );
        fs::write(usr_bin.join("demo-arch"), &launcher).unwrap();
        fs::write(local_bin.join("demo-arch"), &launcher).unwrap();
        fs::write(usr_bin.join("unrelated"), "#!/bin/sh\necho hi\n").unwrap();

        remove_launchers_in(&[usr_bin.clone(), local_bin.clone()], &pkg);

        assert!(!usr_bin.join("demo-arch").exists());
        assert!(!local_bin.join("demo-arch").exists());
        assert!(usr_bin.join("unrelated").exists());

        let _ = fs::remove_dir_all(&root);
    }
}
