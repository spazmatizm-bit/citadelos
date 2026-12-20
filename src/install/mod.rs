pub(crate) mod alt;
pub(crate) mod installer;
mod remove;
mod upgrade;

use crate::registry::latest_packages;
use crate::repo::{
    find_all_packages, find_package_exact, find_package_in_distro, find_package_in_repo,
};
use colored::*;
use installer::Installer;
use remove::remove_package;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub use upgrade::update_all_packages;
pub use upgrade::upgrade_package;

/// Reduce a dependency expression from any supported format to a package name.
///
/// Examples:
/// `libc6 (>= 2.34)` -> `libc6`
/// `glibc>=2.28` -> `glibc`
/// `python3:any` -> `python3`
/// `foo | bar` -> `foo`
///
/// Returns `None` for dependencies that are not installable packages (shared
/// library sonames, rpmlib capabilities, file dependencies, build-only split
/// packages).
fn dependency_base(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.starts_with("rpmlib(")
        || raw.starts_with("rtld(")
        || raw.starts_with("bundled(")
        || raw.starts_with("config(")
        || raw.starts_with("debuginfo(")
        || raw.contains(".so")
        || raw.ends_with("-devel")
        || raw.ends_with("-dev")
        || raw.ends_with("-completion")
        || raw.ends_with("-debuginfo")
        || raw.ends_with("-debug")
    {
        return None;
    }

    let first = raw.split('|').next()?.trim();
    let base = first.split('(').next().unwrap_or(first).trim();
    let name = base
        .split(['>', '<', '=', '~'])
        .next()
        .unwrap_or(base)
        .trim();
    let name = name.trim_end_matches(':');
    let name = name.split(':').next().unwrap_or(name).trim();

    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// Pad a table cell to `width` characters, truncating with an ellipsis.
fn cell(text: &str, width: usize) -> String {
    if text.chars().count() > width {
        let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        format!("{:<width$}", text, width = width)
    }
}

/// Parse a human-readable size from a repository index back into bytes.
fn size_to_bytes(size: Option<&str>) -> u64 {
    let Some(size) = size else {
        return 0;
    };
    let parts: Vec<&str> = size.split_whitespace().collect();
    if parts.len() != 2 {
        return 0;
    }
    let Ok(value) = parts[0].parse::<f64>() else {
        return 0;
    };
    let multiplier = match parts[1] {
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "KiB" => 1024.0,
        _ => 1.0,
    };
    (value * multiplier) as u64
}

/// Select the root package(s) for one `cit install` argument.
///
/// A name may be an exact package, a package group (`lxqt`, `xfce4`,
/// `xfce4-goodies`) or a substring. Group requests expand to every member in
/// the selected repository so desktop meta-packages work like pacman groups.
fn select_packages_for_request(
    pkgname: &str,
    repo_arg: Option<&str>,
    noconfirm: bool,
) -> Option<Vec<crate::repo::Package>> {
    use crate::repo::{exact_by_repo, find_group_members, packages_in_repo};

    let mut packages = find_all_packages(pkgname);
    let mut group_members = find_group_members(pkgname);
    if let Some(repo) = repo_arg {
        packages.retain(|p| p.repo == repo);
        group_members.retain(|p| p.repo == repo);
        if packages.is_empty() && group_members.is_empty() {
            println!("{}", format!("No packages found in repo '{}'", repo).red());
            return None;
        }
    }
    if packages.is_empty() && group_members.is_empty() {
        println!("\n{}", format!("No packages found for '{}'", pkgname).red());
        return None;
    }

    let exact = exact_by_repo(&packages, pkgname);

    // Prefer an exact package name over a group or fuzzy match. If there is
    // no such package, expand a matching package group instead of falling
    // through to `xfce4-*` substring selection.
    if exact.is_empty() && !group_members.is_empty() {
        let repos: std::collections::BTreeSet<String> =
            group_members.iter().map(|p| p.repo.clone()).collect();
        let selected_repo = if repos.len() == 1 || noconfirm {
            repos.iter().next().unwrap().clone()
        } else {
            println!();
            println!(
                "{}",
                format!(
                    ":: Group '{}' is available in {} repositories:",
                    pkgname,
                    repos.len()
                )
                .bold()
            );
            println!();
            let repo_list: Vec<_> = repos.iter().collect();
            for (i, repo) in repo_list.iter().enumerate() {
                println!("   {}) {}", i + 1, repo.cyan());
            }
            print!("\n:: Select a repository (default=1): ");
            std::io::stdout().flush().unwrap();
            let mut input = String::new();
            std::io::stdin().read_line(&mut input).unwrap();
            let n = input.trim().parse::<usize>().unwrap_or(1);
            let idx = if n < 1 || n > repo_list.len() {
                0
            } else {
                n - 1
            };
            repo_list[idx].clone()
        };

        let mut members: Vec<_> = group_members
            .into_iter()
            .filter(|p| p.repo == selected_repo)
            .collect();
        members.sort_by(|a, b| a.name.cmp(&b.name));
        members.dedup_by(|a, b| a.name == b.name);
        if members.is_empty() {
            println!(
                "{}",
                format!("No packages found for group '{}'", pkgname).red()
            );
            return None;
        }
        println!();
        println!(
            "{} group '{}' expands to {} package(s) from {}",
            "::".blue().bold(),
            pkgname.cyan(),
            members.len(),
            selected_repo.yellow()
        );
        return Some(members);
    }

    let pkg = if exact.len() == 1 {
        exact.values().next().unwrap().clone()
    } else if exact.len() > 1 {
        let repos: Vec<_> = exact.iter().collect();
        if noconfirm {
            repos[0].1.clone()
        } else {
            println!();
            println!(
                "{}",
                format!(
                    ":: {} is available in {} repositories:",
                    pkgname,
                    exact.len()
                )
                .bold()
            );
            println!();
            let repo_w = repos
                .iter()
                .map(|(r, _)| r.chars().count())
                .max()
                .unwrap_or(10)
                .clamp(10, 20);
            let ver_w = repos
                .iter()
                .map(|(_, p)| p.version.chars().count())
                .max()
                .unwrap_or(7)
                .clamp(7, 20);
            let size_w = repos
                .iter()
                .map(|(_, p)| p.size.as_deref().unwrap_or("???").chars().count())
                .max()
                .unwrap_or(4)
                .max(4);
            println!(
                "  {:<3}  {:<repo_w$}  {:<ver_w$}  {:>size_w$}  LICENSE",
                "#",
                "REPOSITORY",
                "VERSION",
                "SIZE",
                repo_w = repo_w,
                ver_w = ver_w,
                size_w = size_w
            );
            for (i, (repo, p)) in repos.iter().enumerate() {
                println!(
                    "  {:<3}  {}  {}  {:>size_w$}  {}",
                    i + 1,
                    cell(repo, repo_w).cyan(),
                    cell(&p.version, ver_w).green(),
                    p.size.as_deref().unwrap_or("???"),
                    p.license.as_deref().unwrap_or("Unknown").dimmed(),
                    size_w = size_w
                );
            }
            print!("\n:: Select a repository (default=1): ");
            std::io::stdout().flush().unwrap();
            let mut input = String::new();
            std::io::stdin().read_line(&mut input).unwrap();
            let n = input.trim().parse::<usize>().unwrap_or(1);
            let idx = if n < 1 || n > repos.len() { 0 } else { n - 1 };
            repos[idx].1.clone()
        }
    } else {
        let mut repos_with_matches: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for p in &packages {
            if p.name.starts_with(&format!("{}-", pkgname))
                || p.name.starts_with(&format!("{}_", pkgname))
                || p.name.contains(pkgname)
            {
                repos_with_matches.insert(p.repo.clone());
            }
        }

        if repos_with_matches.is_empty() {
            println!("{}", format!("No packages found for '{}'", pkgname).red());
            return None;
        }

        let selected_repo = if repos_with_matches.len() == 1 || noconfirm {
            repos_with_matches.iter().next().unwrap().clone()
        } else {
            println!();
            println!(
                "{}",
                format!(
                    ":: No exact match for '{}'. Found in {} repositories:",
                    pkgname,
                    repos_with_matches.len()
                )
                .bold()
            );
            println!();
            let repos: Vec<_> = repos_with_matches.iter().collect();
            for (i, r) in repos.iter().enumerate() {
                println!("   {}) {}", i + 1, r.cyan());
            }
            print!("\n:: Select a repository (default=1): ");
            std::io::stdout().flush().unwrap();
            let mut input = String::new();
            std::io::stdin().read_line(&mut input).unwrap();
            let n = input.trim().parse::<usize>().unwrap_or(1);
            let idx = if n < 1 || n > repos.len() { 0 } else { n - 1 };
            repos[idx].clone()
        };

        let in_repo = packages_in_repo(&packages, &selected_repo);

        let prefixed: Vec<&crate::repo::Package> = in_repo
            .iter()
            .filter(|p| {
                p.name.starts_with(&format!("{}-", pkgname))
                    || p.name.starts_with(&format!("{}_", pkgname))
            })
            .collect();

        let candidates: Vec<&crate::repo::Package> = if !prefixed.is_empty() {
            prefixed
        } else {
            in_repo
                .iter()
                .filter(|p| p.name.contains(pkgname))
                .collect()
        };

        if candidates.is_empty() {
            println!("{}", format!("No packages found for '{}'", pkgname).red());
            return None;
        }

        if candidates.len() == 1 || noconfirm {
            candidates[0].clone()
        } else {
            println!();
            println!(
                "{}",
                format!(
                    ":: Found {} packages matching '{}' in {}:",
                    candidates.len(),
                    pkgname,
                    selected_repo
                )
                .bold()
            );
            println!();
            let limit = 50;
            let shown = candidates.len().min(limit);
            let pkg_w = candidates
                .iter()
                .take(limit)
                .map(|p| p.name.chars().count() + p.version.chars().count() + 1)
                .max()
                .unwrap_or(20)
                .clamp(20, 48);
            let size_w = candidates
                .iter()
                .take(limit)
                .map(|p| p.size.as_deref().unwrap_or("???").chars().count())
                .max()
                .unwrap_or(4)
                .max(4);
            println!(
                "  {:<3}  {:<pkg_w$}  {:>size_w$}  LICENSE",
                "#",
                "PACKAGE",
                "SIZE",
                pkg_w = pkg_w,
                size_w = size_w
            );
            for (i, p) in candidates.iter().take(limit).enumerate() {
                let label = format!("{}-{}", p.name, p.version);
                println!(
                    "  {:<3}  {}  {:>size_w$}  {}",
                    i + 1,
                    cell(&label, pkg_w).cyan(),
                    p.size.as_deref().unwrap_or("???"),
                    p.license.as_deref().unwrap_or("Unknown").dimmed(),
                    size_w = size_w
                );
            }
            if candidates.len() > limit {
                println!("   ... and {} more", candidates.len() - limit);
            }
            print!("\n:: Select a package (default=1): ");
            std::io::stdout().flush().unwrap();
            let mut input = String::new();
            std::io::stdin().read_line(&mut input).unwrap();
            let n = input.trim().parse::<usize>().unwrap_or(1);
            let idx = if n < 1 || n > shown { 0 } else { n - 1 };
            candidates[idx].clone()
        }
    };

    Some(vec![pkg])
}

fn find_dependency(dep_name: &str, repo: &str, distro: &str) -> Option<crate::repo::Package> {
    find_package_in_repo(dep_name, repo)
        .or_else(|| find_package_in_distro(dep_name, distro))
        .or_else(|| find_package_exact(dep_name))
        .or_else(|| crate::repo::find_package_providing(dep_name, Some(repo), Some(distro)))
}

#[allow(clippy::too_many_arguments)]
pub fn install_packages(
    pkgnames: &[String],
    repo_arg: Option<&str>,
    deps_mode: &str,
    noconfirm: bool,
    dry_run: bool,
) -> bool {
    let is_local =
        |name: &str| name.ends_with(".citpkg") || name.starts_with("./") || name.starts_with("/");
    let has_local = pkgnames.iter().any(|name| is_local(name));

    // Host installs write to the live filesystem. Ask for sudo up front
    // instead of aborting; a remote dry run only reads and needs no root.
    if !crate::citadel::is_root() && (!dry_run || has_local) {
        if let Err(e) = crate::citadel::escalate(&[]) {
            eprintln!("{} {}", "error:".red().bold(), e);
            return false;
        }
    }

    let mut remote: Vec<String> = Vec::new();
    let mut local_ok = true;
    for pkgname in pkgnames {
        if is_local(pkgname) {
            if let Err(e) = crate::citpkg::install_local_citpkg(pkgname, noconfirm) {
                eprintln!("{} {}", "error:".red().bold(), e);
                local_ok = false;
            }
        } else {
            remote.push(pkgname.clone());
        }
    }
    if remote.is_empty() {
        return local_ok;
    }

    if dry_run {
        println!(
            "{} mode=host (/), noconfirm={}, dry_run=true",
            "[dry-run]".yellow().bold(),
            noconfirm
        );
    }

    let mut roots: Vec<crate::repo::Package> = Vec::new();
    for pkgname in &remote {
        let Some(selected) = select_packages_for_request(pkgname, repo_arg, noconfirm) else {
            return false;
        };
        for pkg in selected {
            if !roots
                .iter()
                .any(|p| p.name == pkg.name && p.repo == pkg.repo)
            {
                roots.push(pkg);
            }
        }
    }
    let explicit_names: std::collections::HashSet<String> =
        roots.iter().map(|pkg| pkg.name.clone()).collect();

    println!("{}", ":: Resolving dependencies...".bold());

    let mut deps_to_install: Vec<crate::repo::Package> = Vec::new();
    let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();

    fn resolve_deps(
        pkg: &crate::repo::Package,
        distro: &str,
        visited: &mut std::collections::HashSet<String>,
        result: &mut Vec<crate::repo::Package>,
        depth: usize,
    ) {
        if depth > 32 {
            return;
        }
        for raw in &pkg.dependencies {
            let Some(dep_name) = dependency_base(raw) else {
                continue;
            };
            if dep_name == pkg.name {
                continue;
            }
            let key = dep_name.clone();
            if visited.contains(&key) {
                continue;
            }
            visited.insert(key.clone());

            let dep_pkg = find_dependency(&dep_name, &pkg.repo, distro);

            match dep_pkg {
                Some(dp) => {
                    resolve_deps(&dp, distro, visited, result, depth + 1);

                    if !result
                        .iter()
                        .any(|p| p.name == dp.name && p.repo == dp.repo)
                    {
                        result.push(dp);
                    }
                }
                None => {
                    println!("  {} {} not found in {}", "✗".red(), dep_name.red(), distro);
                }
            }
        }
    }

    for pkg in &roots {
        let distro = pkg.repo.split('/').next().unwrap_or("").to_string();

        // ═══════════════════════════════════════════════════════════
        // ГИБРИДНЫЙ РЕЗОЛВЕР (index.toml + старый путь)
        // ═══════════════════════════════════════════════════════════

        let local_index = crate::repo::load_local_index();
        let in_local = local_index.find(&pkg.name).is_some()
            || !local_index.find_by_provides(&pkg.name).is_empty();

        if in_local && deps_mode != "none" {
            // Резолвер через index.toml
            let mode = crate::resolver::DepsMode::parse(deps_mode);
            match crate::resolver::resolve(&pkg.name, &local_index, mode) {
                Ok(plan) => {
                    for pp in plan.packages {
                        let package = if pp.name == pkg.name {
                            pkg.clone()
                        } else {
                            crate::repo::Package {
                                name: pp.name.clone(),
                                version: pp.version.clone(),
                                repo: pp.repo.clone(),
                                size: Some(crate::utils::format_size(pp.size)),
                                license: None,
                                dependencies: vec![],
                                provides: vec![],
                                filename: Some(pp.filename.clone()),
                                sha256: None,
                                groups: Vec::new(),
                                conflicts: Vec::new(),
                            }
                        };
                        if !deps_to_install.iter().any(|p| p.name == package.name) {
                            deps_to_install.push(package);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("\n{} {}", "error:".red().bold(), e);
                    return false;
                }
            }
        } else {
            // Старый путь: Arch/Debian/Fedora
            match deps_mode {
                "none" => {}
                "full" => {
                    resolve_deps(pkg, &distro, &mut visited, &mut deps_to_install, 0);
                }
                _ => {
                    for raw in &pkg.dependencies {
                        let Some(dep_name) = dependency_base(raw) else {
                            continue;
                        };
                        if dep_name == pkg.name {
                            continue;
                        }
                        if visited.contains(&dep_name) {
                            continue;
                        }
                        visited.insert(dep_name.clone());

                        let dep_pkg = find_dependency(&dep_name, &pkg.repo, &distro);

                        if let Some(dp) = dep_pkg {
                            if !deps_to_install.iter().any(|p| p.name == dp.name) {
                                deps_to_install.push(dp);
                            }
                        } else {
                            println!(
                                "   {} {} {}",
                                "✗".red(),
                                dep_name.red(),
                                "(not found)".dimmed()
                            );
                        }
                    }
                }
            }
        }

        // Добавляем сам pkg только один раз
        if !deps_to_install.iter().any(|p| p.name == pkg.name) {
            deps_to_install.push(pkg.clone());
        }
    }

    // ═══════════════════════════════════════════════════════════
    // ПОДТВЕРЖДЕНИЕ
    // ═══════════════════════════════════════════════════════════

    let installer = Installer::new();

    let mut all: Vec<crate::repo::Package> = Vec::new();
    for dep in &deps_to_install {
        if !all.iter().any(|p| p.name == dep.name) {
            all.push(dep.clone());
        }
    }
    for root in &roots {
        if let Some(existing) = all.iter_mut().find(|p| p.name == root.name) {
            *existing = root.clone();
        } else {
            all.push(root.clone());
        }
    }

    if dry_run {
        println!();
        println!("{}", ":: Dry run — nothing installed".yellow().bold());
        return true;
    }

    // Host installs write into the live filesystem, so validate the whole
    // batch up front instead of discovering a conflict halfway through.
    let mut host_skip: std::collections::HashSet<String> = std::collections::HashSet::new();
    let latest = crate::registry::Registry::open().latest_packages();
    for p in &all {
        let Some(entry) = latest.get(&p.name) else {
            continue;
        };
        if entry.alt {
            if entry.path != "/" {
                if explicit_names.contains(&p.name) {
                    eprintln!(
                        "{} package '{}' is already installed at the legacy location {}. \
                         Remove it first: cit remove {}",
                        "error:".red().bold(),
                        p.name,
                        entry.path,
                        p.name
                    );
                    return false;
                }
                eprintln!(
                    "  {} dependency '{}' is installed at the legacy location {}; not merging it into the host",
                    "\u{26a0}".yellow().bold(),
                    p.name,
                    entry.path
                );
                host_skip.insert(p.name.clone());
            }
        } else if explicit_names.contains(&p.name) {
            eprintln!(
                "{} package '{}' is already installed as a legacy tier package (t{}). \
                 Remove it first: cit remove {}",
                "error:".red().bold(),
                p.name,
                entry.tier,
                p.name
            );
            return false;
        } else {
            // A dependency that lives in a legacy /citadel tree is not merged
            // into the host a second time; let the host provide it.
            eprintln!(
                "  {} dependency '{}' is installed at legacy tier t{}; not merging it into the host",
                "\u{26a0}".yellow().bold(),
                p.name,
                entry.tier
            );
            host_skip.insert(p.name.clone());
        }
    }

    let pending: Vec<&crate::repo::Package> = all
        .iter()
        .filter(|p| !host_skip.contains(&p.name) && !installer.is_installed(p))
        .collect();
    let pending_bytes: u64 = pending
        .iter()
        .map(|p| size_to_bytes(p.size.as_deref()))
        .sum();

    if pending.is_empty() {
        println!();
        let noun = if all.len() == 1 {
            "package is"
        } else {
            "packages are"
        };
        println!(
            "{} All {} {} already installed.",
            "✓".green().bold(),
            all.len(),
            noun
        );
        return true;
    }

    let word = if pending.len() == 1 {
        "package"
    } else {
        "packages"
    };
    println!();
    println!(
        "{}",
        format!(
            ":: Will install {} {} ({}):",
            pending.len(),
            word,
            crate::utils::format_size(pending_bytes)
        )
        .bold()
    );
    let name_w = pending
        .iter()
        .map(|p| p.name.chars().count() + p.version.chars().count() + 1)
        .max()
        .unwrap_or(20)
        .clamp(20, 48);
    for p in &pending {
        let label = format!("{}-{}", p.name, p.version);
        println!(
            "   {} {:>10}",
            cell(&label, name_w).cyan(),
            p.size.as_deref().unwrap_or("???")
        );
    }

    if !noconfirm {
        println!();
        print!("{} ", ":: Proceed with installation? [Y/n]".bold());
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        let ans = input.trim().to_lowercase();
        if ans == "n" || ans == "no" {
            println!("{}", "Cancelled.".yellow());
            return true;
        }
    }

    use crate::ui::{InstallProgress, ProgressMode};

    let display: Vec<(String, u64)> = pending
        .iter()
        .map(|p| {
            (
                format!("{}-{}", p.name, p.version),
                size_to_bytes(p.size.as_deref()),
            )
        })
        .collect();

    let noun = if pending.len() == 1 {
        "package"
    } else {
        "packages"
    };
    println!(
        "\n{}",
        format!(":: Installing {} {}...", pending.len(), noun).bold()
    );

    let mode = ProgressMode::Normal;
    let prog = InstallProgress::new(&display, mode);

    let started = std::time::Instant::now();
    let mut failures: Vec<String> = Vec::new();

    for (i, p) in pending.iter().copied().enumerate() {
        prog.start_package(i);
        let bar = prog.bar(i);
        let total = Some(prog.total_bar());

        let reason = if explicit_names.contains(&p.name) {
            "explicit"
        } else {
            "auto"
        };
        let result = installer.install_package_host(p, bar.as_ref(), total, reason, Some(&prog));
        if let Err(e) = result {
            prog.fail_package(i);
            eprintln!("  \u{2717} Failed to install {}: {}", p.name, e);
            failures.push(format!("{}-{}: {}", p.name, p.version, e));
            continue;
        }
        prog.finish_package(i);
    }
    prog.finish_all();
    prog.clear();

    let installed_count = pending.iter().filter(|p| installer.is_installed(p)).count();

    let duration = started.elapsed();
    let elapsed = if duration.as_secs_f64() < 1.0 {
        format!("{} ms", duration.as_millis())
    } else {
        format!("{:.1}s", duration.as_secs_f64())
    };

    println!();
    if failures.is_empty() {
        let word = if installed_count == 1 {
            "package"
        } else {
            "packages"
        };
        println!(
            "{} Installed {} {} ({}) in {}.",
            "✓".green().bold(),
            installed_count,
            word,
            crate::utils::format_size(pending_bytes),
            elapsed
        );
        true
    } else {
        println!(
            "{} {} installed, {} failed ({}).",
            "✗".red().bold(),
            installed_count,
            failures.len(),
            crate::utils::format_size(pending_bytes)
        );
        for failure in &failures {
            println!("   {} {}", "✗".red(), failure.red());
        }
        false
    }
}

/// Install a single package. Kept as a thin wrapper for source builds and
/// callers that still resolve one dependency at a time.
#[allow(clippy::too_many_arguments)]
pub fn install_package(
    pkgname: &str,
    repo_arg: Option<&str>,
    deps_mode: &str,
    noconfirm: bool,
    dry_run: bool,
) {
    install_packages(
        &[pkgname.to_string()],
        repo_arg,
        deps_mode,
        noconfirm,
        dry_run,
    );
}
pub fn remove_package_cmd(pkgname: &str, force: bool, noconfirm: bool, no_deps: bool) {
    remove_package(pkgname, force, noconfirm, no_deps);
}

fn installed_package_entries() -> Vec<(String, String, String, std::path::PathBuf)> {
    use std::path::PathBuf;

    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    let mut packages: Vec<(String, String, String, PathBuf)> = Vec::new();

    let looks_installed = remove::is_package_dir;

    let push_local =
        |packages: &mut Vec<(String, String, String, PathBuf)>, dir: &Path, label: &str| {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let pkg_path = entry.path();
                    if !pkg_path.is_dir() || !looks_installed(&pkg_path) {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().to_string();
                    let version = crate::pkgmeta::installed_version(&pkg_path)
                        .unwrap_or_else(|| "?".to_string());
                    packages.push((name, version, label.to_string(), pkg_path));
                }
            }
        };

    let push_repos =
        |packages: &mut Vec<(String, String, String, PathBuf)>, base: &Path, tier: u8| {
            let Ok(distro_entries) = fs::read_dir(base) else {
                return;
            };
            for distro_entry in distro_entries.flatten() {
                let distro_path = distro_entry.path();
                if !distro_path.is_dir() {
                    continue;
                }
                let distro = distro_entry.file_name().to_string_lossy().to_string();
                if distro.starts_with('.') || distro == "local" {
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
                    let Ok(pkg_entries) = fs::read_dir(&repo_path) else {
                        continue;
                    };
                    for pkg_entry in pkg_entries.flatten() {
                        let pkg_path = pkg_entry.path();
                        if !pkg_path.is_dir() || !looks_installed(&pkg_path) {
                            continue;
                        }
                        let name = pkg_entry.file_name().to_string_lossy().to_string();
                        let version = crate::pkgmeta::installed_version(&pkg_path)
                            .unwrap_or_else(|| "?".to_string());
                        let label = if tier == 4 {
                            format!("{}/{}", distro, repo)
                        } else {
                            format!("{}/{} (t{})", distro, repo, tier)
                        };
                        packages.push((name, version, label, pkg_path));
                    }
                }
            }
        };

    // User-scoped tiers (t4 packages, t5 isolated environments).
    for tier in [4u8, 5] {
        let base = PathBuf::from(format!("/citadel/t{}/{}", tier, user));
        if !base.exists() {
            continue;
        }
        let local_label = if tier == 4 {
            "local".to_string()
        } else {
            format!("local (t{})", tier)
        };
        push_local(&mut packages, &base.join("local"), &local_label);
        push_repos(&mut packages, &base, tier);
    }

    // System tiers (t1–t3) are shared by every user.
    for tier in 1..=3u8 {
        let base = PathBuf::from(format!("/citadel/t{}", tier));
        push_local(
            &mut packages,
            &base.join("local"),
            &format!("local (t{})", tier),
        );
        push_repos(&mut packages, &base, tier);
    }

    // Host-merged packages live outside /citadel; the registry is authoritative.
    let reg = crate::registry::Registry::open();
    let home_prefix = crate::citadel::home().to_string_lossy().to_string();
    let mut seen: std::collections::HashSet<String> =
        packages.iter().map(|p| p.0.clone()).collect();
    for entry in reg.installed_packages() {
        if !entry.alt {
            continue;
        }
        // Legacy user-scoped alt packages belong to one user's home. The
        // registry is global, so do not show another user's package here.
        if entry.path != "/" && !entry.path.starts_with(&home_prefix) {
            continue;
        }
        if !seen.insert(entry.name.clone()) {
            continue;
        }
        let label = if entry.path == "/" {
            entry.repo
        } else {
            format!("{} (legacy alt)", entry.repo)
        };
        packages.push((entry.name, entry.version, label, PathBuf::from(entry.path)));
    }

    packages.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
    packages
}

/// Number of packages installed through cit across all tiers, including
/// `--alt` installs tracked only by the registry. Suitable for scripts and
/// fastfetch, so it prints nothing else.
pub fn count_installed_packages() -> usize {
    installed_package_entries().len()
}

pub fn list_installed_packages() {
    let packages = installed_package_entries();
    if packages.is_empty() {
        println!("{}", "No packages installed".red());
        return;
    }

    println!(
        "\n{}",
        format!("Installed packages ({}):", packages.len())
            .bold()
            .green()
    );

    let name_w = packages
        .iter()
        .map(|p| p.0.len())
        .max()
        .unwrap_or(10)
        .max(10);
    let ver_w = packages.iter().map(|p| p.1.len()).max().unwrap_or(7).max(7);

    for (name, version, repo, _path) in &packages {
        println!(
            "  {:<name_w$}  {:<ver_w$}  {}",
            name.cyan(),
            version.green(),
            repo.yellow(),
            name_w = name_w,
            ver_w = ver_w,
        );
    }
}
mod ebuild;
mod eclasses;
mod pkgbuild;
mod sinstall;

pub use sinstall::source_install;

pub fn generate_conf() {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let config_path = format!("{}/.cit.conf", home);

    if std::path::Path::new(&config_path).exists() {
        print!(
            "{}",
            format!(
                "Config file already exists at {}. Overwrite? [y/N] ",
                config_path
            )
            .yellow()
        );
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        if input.trim().to_lowercase() != "y" {
            println!("{}", "Generation cancelled.".yellow());
            return;
        }
    }

    let config = include_str!("../../cit-mk/examples/cit.conf");

    if let Err(e) = std::fs::write(&config_path, config) {
        println!("{}", format!("Failed to write config: {}", e).red());
        return;
    }

    println!(
        "{}",
        format!("✓ Config generated at {}", config_path)
            .green()
            .bold()
    );
}

pub fn registry_rebuild() {
    use crate::registry::{record_dir, PackageEntry, Registry};

    println!();
    println!(
        "{}",
        ":: Rebuilding registry from existing packages...".bold()
    );
    println!();

    let reg = Registry::open();
    let previous = reg.latest_packages();
    let installed = remove::find_installed();
    let on_disk: std::collections::HashSet<String> = installed
        .iter()
        .filter(|p| p.path.exists())
        .map(|p| p.path.to_string_lossy().to_string())
        .collect();

    let mut count = 0;
    for pkg in &installed {
        let path = pkg.path.to_string_lossy().to_string();
        let old = previous.get(&pkg.name);
        let _ = reg.record_package(PackageEntry {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            repo: pkg.repo.clone(),
            tier: pkg.tier,
            path: path.clone(),
            installed_at: old.map(|e| e.installed_at).unwrap_or(0),
            reason: old
                .map(|e| e.reason.clone())
                .unwrap_or_else(|| "explicit".to_string()),
            alt: pkg.alt,
        });

        if !pkg.alt {
            let _ = record_dir(
                &reg,
                &pkg.path,
                &pkg.name,
                &pkg.version,
                &pkg.repo,
                pkg.tier,
            );
        }

        let _ = reg.journal(
            "rebuild",
            &pkg.name,
            &pkg.version,
            &pkg.repo,
            pkg.tier,
            &path,
        );

        println!(
            "  {} {}-{} ({})",
            "✓".green(),
            pkg.name.cyan(),
            pkg.version.green(),
            pkg.repo.yellow()
        );
        count += 1;
    }

    // Drop registry entries whose package tree no longer exists.  Without
    // this, removed or manually deleted packages keep showing up in doctor,
    // autoremove and dependency checks forever.
    let mut stale = 0;
    for entry in reg.installed_packages() {
        if on_disk.contains(&entry.path) {
            continue;
        }
        if entry.alt && Path::new(&entry.path).exists() {
            continue;
        }
        let _ = reg.remove_package(&entry.name);
        let _ = reg.record_package_removed(&entry);
        stale += 1;
    }

    // File records can outlive their package record (for example a launcher
    // in an old test HOME).  A rebuild from disk drops them too.
    let mut stale_files = 0;
    for file in reg.current_files() {
        if file.is_symlink || Path::new(&file.path).exists() {
            continue;
        }
        let _ = reg.remove_file(&file);
        stale_files += 1;
    }

    println!();
    println!(
        "{} {} package(s) recorded{}.",
        "::".bold(),
        count,
        if stale > 0 || stale_files > 0 {
            format!(
                ", {} stale package(s) and {} stale file(s) removed",
                stale, stale_files
            )
        } else {
            String::new()
        }
    );
    println!();
}
/// Names of installed packages that other installed packages depend on.
///
/// `autoremove` may only delete `auto` packages that nothing else needs, so
/// walk the dependency graph starting from explicitly installed packages.
fn needed_packages(
    latest: &std::collections::HashMap<String, crate::registry::PackageEntry>,
) -> std::collections::HashSet<String> {
    use std::collections::HashSet;

    let mut needed = HashSet::new();
    let mut queue: Vec<String> = latest
        .values()
        .filter(|p| p.reason != "auto")
        .map(|p| p.name.clone())
        .collect();
    let mut visited = HashSet::new();

    while let Some(name) = queue.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let Some(entry) = latest.get(&name) else {
            continue;
        };
        let deps = if entry.alt {
            crate::pkgmeta::read_dependencies(&crate::install::alt::meta_dir_for(
                &entry.name,
                &entry.path,
            ))
        } else {
            crate::pkgmeta::read_dependencies(Path::new(&entry.path))
        };
        for dep in deps {
            let dep = dep
                .split(['>', '<', '=', ' '])
                .next()
                .unwrap_or(&dep)
                .trim()
                .to_string();
            if dep.is_empty() || !latest.contains_key(&dep) {
                continue;
            }
            if needed.insert(dep.clone()) {
                queue.push(dep);
            }
        }
    }
    needed
}

pub fn autoremove(noconfirm: bool) {
    use crate::registry::Registry;

    println!();
    println!("{}", ":: Looking for orphaned packages...".bold());
    println!();

    let reg = Registry::open();
    let latest = latest_packages(reg.read_packages());
    let needed = needed_packages(&latest);

    let orphans: Vec<_> = latest
        .values()
        .filter(|p| p.reason == "auto" && !needed.contains(&p.name))
        .collect();

    if orphans.is_empty() {
        println!("{}", "No orphaned packages.".green());
        return;
    }

    println!(
        "{}",
        format!("Found {} orphaned package(s):", orphans.len()).bold()
    );
    for p in &orphans {
        println!(
            "  {} {}-{} ({})",
            "·".dimmed(),
            p.name.cyan(),
            p.version.green(),
            p.repo.yellow()
        );
    }

    if !crate::citadel::is_root() {
        if let Err(e) = crate::citadel::escalate(&[]) {
            eprintln!("{} {}", "error:".red().bold(), e);
            return;
        }
    }

    if !noconfirm {
        print!("\nRemove them? [Y/n] ");
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        if input.trim().to_lowercase() == "n" {
            println!("{}", "Cancelled.".yellow());
            return;
        }
    }

    println!();
    let mut removed = 0;
    for p in &orphans {
        print!(
            " {} {}-{} ... ",
            "·".dimmed(),
            p.name.cyan(),
            p.version.green()
        );
        std::io::stdout().flush().unwrap();
        match remove_package_silent(&p.name) {
            Ok(_) => {
                println!("{}", "done".green());
                removed += 1;
            }
            Err(e) => {
                println!("{}", format!("failed: {}", e).red());
            }
        }
    }
    println!();
    println!(
        "{}",
        format!(":: {} package(s) removed.", removed).green().bold()
    );
}

fn remove_package_silent(name: &str) -> Result<(), String> {
    use crate::registry::Registry;
    let reg = Registry::open();
    let entry = reg
        .latest_packages()
        .remove(name)
        .ok_or_else(|| format!("package '{}' not in registry", name))?;
    remove::remove_entry(&entry)
}

pub fn clean_cache(all: bool) {
    let cache = "/citadel/cache";
    let pkgs = format!("{}/pkgs", cache);
    let repos = format!("{}/repos", cache);
    let source = format!("{}/source", cache);

    println!();
    println!("{}", ":: Cleaning cache...".bold());

    let mut removed_count = 0;
    if let Ok(entries) = fs::read_dir(cache) {
        for e in entries.flatten() {
            if e.path().extension().is_some_and(|x| x == "pkg") {
                let _ = fs::remove_file(e.path());
                removed_count += 1;
            }
        }
    }
    if removed_count > 0 {
        println!("  {} removed {} .pkg files", "✓".green(), removed_count);
    }
    if std::path::Path::new(&pkgs).exists() {
        let size = dir_size(&pkgs);
        let _ = fs::remove_dir_all(&pkgs);
        println!(
            "  {} removed {} ({})",
            "✓".green(),
            pkgs,
            crate::utils::format_size(size)
        );
    }

    if all && std::path::Path::new(&repos).exists() {
        let size = dir_size(&repos);
        let _ = fs::remove_dir_all(&repos);
        println!(
            "  {} removed {} ({})",
            "✓".green(),
            repos,
            crate::utils::format_size(size)
        );
    }

    if all && std::path::Path::new(&source).exists() {
        let size = dir_size(&source);
        let _ = fs::remove_dir_all(&source);
        println!(
            "  {} removed {} ({})",
            "✓".green(),
            source,
            crate::utils::format_size(size)
        );
    }

    println!();
    println!("{}", ":: Cache cleaned.".green().bold());
}

fn dir_size(path: &str) -> u64 {
    let mut total = 0u64;
    fn walk(p: &std::path::Path, total: &mut u64) {
        if let Ok(entries) = fs::read_dir(p) {
            for e in entries.flatten() {
                if let Ok(m) = e.metadata() {
                    if m.is_dir() {
                        walk(&e.path(), total);
                    } else {
                        *total += m.len();
                    }
                }
            }
        }
    }
    walk(std::path::Path::new(path), &mut total);
    total
}

pub fn fix_interrupted() {
    use crate::registry::Registry;

    println!();
    println!("{}", ":: Checking for interrupted transactions...".bold());

    let reg = Registry::open();
    let journal_path = "/citadel/registry/journal.jsonl";

    let content = match fs::read_to_string(journal_path) {
        Ok(c) => c,
        Err(_) => {
            println!("{}", "No journal found.".green());
            return;
        }
    };

    let mut installs: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut removals: std::collections::HashSet<String> = std::collections::HashSet::new();

    for line in content.lines() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            let action = v["action"].as_str().unwrap_or("");
            let pkg = v["pkg"].as_str().unwrap_or("").to_string();
            match action {
                "install" => {
                    installs.insert(pkg);
                }
                "remove" | "autoremove" => {
                    removals.insert(pkg);
                }
                _ => {}
            }
        }
    }

    let packages = reg.read_packages();
    let installed: std::collections::HashSet<String> =
        packages.iter().map(|p| p.name.clone()).collect();

    let orphans: Vec<String> = installs
        .iter()
        .filter(|p| !installed.contains(*p))
        .cloned()
        .collect();

    if orphans.is_empty() {
        println!("{}", "No interrupted transactions.".green());
    } else {
        println!(
            "{}",
            format!("Found {} interrupted install(s):", orphans.len()).bold()
        );
        for o in &orphans {
            println!("  {} {}", "·".dimmed(), o.cyan());
        }

        print!("\nClean up? [Y/n] ");
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        if input.trim().to_lowercase() == "n" {
            println!("{}", "Cancelled.".yellow());
            return;
        }
    }

    clean_cache(false);

    let (staging_dirs, staging_bytes) = clean_staging();
    if staging_dirs > 0 {
        println!(
            "  {} removed {} interrupted staging dir(s) ({})",
            "✓".green(),
            staging_dirs,
            crate::utils::format_size(staging_bytes)
        );
    } else {
        println!("  {} no leftover staging directories", "·".dimmed());
    }

    let parts = clean_partials();
    if parts > 0 {
        println!("  {} removed {} partial download(s)", "✓".green(), parts);
    }

    if clean_env_file() {
        println!(
            "  {} removed global LD_LIBRARY_PATH from ~/.citadel_env.sh",
            "✓".green()
        );
    }

    println!();
    println!("{}", ":: Fixed.".green().bold());
}

/// Replace an old `~/.citadel_env.sh` that still exports the global library
/// path. Returns true when the file was rewritten.
fn clean_env_file() -> bool {
    let home = std::env::var("HOME").unwrap_or_default();
    let path = format!("{}/.citadel_env.sh", home);
    let stale = fs::read_to_string(&path)
        .map(|content| content.contains("LD_LIBRARY_PATH"))
        .unwrap_or(false);
    if stale {
        let _ = fs::remove_file(&path);
    }
    stale
}

/// Remove `/citadel/cache/.staging/*` left behind by interrupted installs.
fn clean_staging() -> (usize, u64) {
    let staging = crate::citadel::cache_dir().join(".staging");
    let mut count = 0usize;
    let mut bytes = 0u64;
    if let Ok(entries) = fs::read_dir(&staging) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            bytes += dir_size(&path.to_string_lossy());
            if fs::remove_dir_all(&path).is_ok() {
                count += 1;
            }
        }
    }

    // Hook scripts are written while a hook runs; anything left is stale.
    let hooks = crate::citadel::cache_dir().join("hooks");
    if let Ok(entries) = fs::read_dir(&hooks) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "sh") {
                let _ = fs::remove_file(path);
            }
        }
    }

    (count, bytes)
}

/// Remove `*.part` files from partial downloads.
fn clean_partials() -> usize {
    let cache = crate::citadel::cache_dir();
    let mut count = 0;
    if let Ok(entries) = fs::read_dir(&cache) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "part") && fs::remove_file(path).is_ok() {
                count += 1;
            }
        }
    }
    count
}

pub fn essential_cmd(action: crate::cli::EssentialAction) {
    use crate::cli::EssentialAction;
    use crate::registry::Registry;

    let reg = Registry::open();
    let _ = reg.ensure_essential();

    match action {
        EssentialAction::List => {
            let list = reg.list_essential();
            println!();
            println!(
                "{}",
                format!(":: Essential packages ({}):", list.len()).bold()
            );
            println!();
            for (name, _) in list {
                println!("  {} {}", "·".dimmed(), name.cyan());
            }
        }
        EssentialAction::Add { package, tier: _ } => match reg.add_essential(&package, 0) {
            Ok(_) => println!(
                "{} {} added as essential",
                "✓".green().bold(),
                package.cyan()
            ),
            Err(e) => eprintln!("{} {}", "error:".red().bold(), e),
        },
        EssentialAction::Remove { package } => match reg.remove_essential(&package) {
            Ok(_) => println!(
                "{} {} removed from essential",
                "✓".green().bold(),
                package.cyan()
            ),
            Err(e) => eprintln!("{} {}", "error:".red().bold(), e),
        },
    }
}

pub fn news_cmd(package: Option<&str>, tier_filter: Option<u8>, limit: usize) {
    let journal_path = "/citadel/registry/journal.jsonl";
    let content = match fs::read_to_string(journal_path) {
        Ok(c) => c,
        Err(_) => {
            println!("{}", "No activity yet.".dimmed());
            return;
        }
    };

    #[derive(Debug)]
    struct Entry {
        ts: u64,
        action: String,
        pkg: String,
        version: String,
        repo: String,
        tier: u8,
    }

    let mut entries: Vec<Entry> = Vec::new();
    for line in content.lines() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            let e = Entry {
                ts: v["ts"].as_u64().unwrap_or(0),
                action: v["action"].as_str().unwrap_or("?").to_string(),
                pkg: v["pkg"].as_str().unwrap_or("?").to_string(),
                version: v["version"].as_str().unwrap_or("?").to_string(),
                repo: v["repo"].as_str().unwrap_or("?").to_string(),
                tier: v["tier"].as_u64().unwrap_or(0) as u8,
            };
            if let Some(pkg) = package {
                if e.pkg != pkg {
                    continue;
                }
            }
            if let Some(t) = tier_filter {
                if e.tier != t {
                    continue;
                }
            }
            entries.push(e);
        }
    }

    if entries.is_empty() {
        println!("{}", "No activity found.".dimmed());
        return;
    }

    entries.sort_by_key(|e| std::cmp::Reverse(e.ts));
    entries.truncate(limit);

    if let Some(pkg) = package {
        println!();
        println!("{}", format!(":: {} — activity", pkg).bold());
        println!();
    } else {
        println!();
        let title = ":: Recent CIT activity".to_string();
        println!("{}", title.bold());
        println!();
    }

    fn fmt_ts(ts: u64) -> String {
        let secs = ts;
        let days = secs / 86400;
        let rem = secs % 86400;
        let h = rem / 3600;
        let m = (rem % 3600) / 60;

        let mut year = 1970i32;
        let mut d = days as i32;
        loop {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            let dy = if leap { 366 } else { 365 };
            if d < dy {
                break;
            }
            d -= dy;
            year += 1;
        }
        let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
        let months = [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        let mut month = 0;
        for (i, &days_in_m) in months.iter().enumerate() {
            if d < days_in_m {
                month = i + 1;
                break;
            }
            d -= days_in_m;
        }
        let day = d + 1;
        format!("{:04}-{:02}-{:02} {:02}:{:02}", year, month, day, h, m)
    }

    let action_w = entries
        .iter()
        .map(|e| e.action.len())
        .max()
        .unwrap_or(6)
        .max(6);
    let pkg_w = entries
        .iter()
        .map(|e| format!("{}-{}", e.pkg, e.version).len())
        .max()
        .unwrap_or(20)
        .max(20);

    for e in &entries {
        let action_colored = match e.action.as_str() {
            "install" => e.action.green(),
            "remove" => e.action.red(),
            "upgrade" => e.action.yellow(),
            "autoremove" => e.action.dimmed(),
            "rebuild" => e.action.cyan(),
            "interrupted" => e.action.red().bold(),
            _ => e.action.normal(),
        };

        println!(
            " {}  {:<action_w$}  {:<pkg_w$}  {}",
            fmt_ts(e.ts).dimmed(),
            action_colored,
            format!("{}-{}", e.pkg, e.version).cyan(),
            e.repo.yellow(),
            action_w = action_w,
            pkg_w = pkg_w,
        );
    }

    println!();
    println!("{}", format!("{} entries", entries.len()).dimmed());
    println!();
}

/// Extract the executable path from a CIT launcher script.
fn launcher_target(content: &str) -> Option<String> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("exec '") {
            let end = rest.find('\'')?;
            return Some(rest[..end].to_string());
        }
    }
    None
}

pub fn doctor_cmd(show: bool) {
    use crate::registry::Registry;

    println!();
    println!("{}", ":: CIT Doctor".bold());
    println!();

    let reg = Registry::open();
    let _ = reg.ensure_essential();
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());

    let mut problems = 0usize;

    let essentials = reg.list_essential();
    let essential_cfg = reg.load_essential();
    let installed = reg.installed_packages();
    let installed_names: std::collections::HashSet<String> =
        installed.iter().map(|p| p.name.clone()).collect();

    /// Files that prove a non-CIT host already provides an essential package.
    fn host_provides(name: &str) -> bool {
        let candidates: &[&str] = match name {
            "glibc" | "libc6" => &[
                "/lib/libc.so.6",
                "/lib64/libc.so.6",
                "/usr/lib/libc.so.6",
                "/usr/lib64/libc.so.6",
            ],
            "ca-certificates" => &[
                "/etc/ssl/certs/ca-certificates.crt",
                "/etc/pki/tls/certs/ca-bundle.crt",
                "/etc/ssl/certs",
            ],
            "dbus" => &[
                "/usr/bin/dbus-daemon",
                "/usr/share/dbus-1/system.conf",
                "/etc/dbus-1/system.conf",
            ],
            "systemd" | "runit" | "openrc" | "dinit" | "sysvinit" => &[
                "/sbin/init",
                "/usr/sbin/init",
                "/usr/lib/systemd/systemd",
                "/sbin/openrc-init",
            ],
            _ => &[],
        };
        candidates
            .iter()
            .any(|path| std::path::Path::new(path).exists())
    }

    fn is_available(name: &str, installed: &std::collections::HashSet<String>) -> bool {
        if installed.contains(name) {
            return true;
        }
        let paths = ["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/local/bin"];
        for p in &paths {
            if std::path::Path::new(&format!("{}/{}", p, name)).exists() {
                return true;
            }
        }
        host_provides(name)
    }

    fn find_path(paths: &[String]) -> Option<String> {
        for p in paths {
            if std::path::Path::new(p).exists() {
                return Some(p.clone());
            }
            if p.ends_with('*') {
                let dir = std::path::Path::new(p).parent();
                let prefix = std::path::Path::new(p)
                    .file_name()
                    .map(|n| n.to_string_lossy().trim_end_matches('*').to_string())
                    .unwrap_or_default();
                if let Some(dir) = dir {
                    if let Ok(entries) = fs::read_dir(dir) {
                        for e in entries.flatten() {
                            let name = e.file_name().to_string_lossy().to_string();
                            if name.starts_with(&prefix) {
                                return Some(e.path().to_string_lossy().to_string());
                            }
                        }
                    }
                }
            }
        }
        None
    }

    let mut direct_found: Vec<(String, u8, String)> = Vec::new();
    let mut direct_missing: Vec<(String, u8)> = Vec::new();

    for (name, tier) in &essentials {
        if is_available(name, &installed_names) {
            let where_ = if installed_names.contains(name) {
                "in registry".to_string()
            } else {
                "in system".to_string()
            };
            direct_found.push((name.clone(), *tier, where_));
        } else {
            direct_missing.push((name.clone(), *tier));
        }
    }

    let mut alt_found: Vec<(String, String)> = Vec::new();
    let mut alt_missing: Vec<(String, Vec<String>)> = Vec::new();

    for (group, alt) in &essential_cfg.alternatives {
        let pkg_ok = alt.packages.iter().find(|p| installed_names.contains(*p));
        let bin_ok = alt
            .packages
            .iter()
            .find(|p| is_available(p, &installed_names));
        let builtin_paths: Vec<String> = match group.as_str() {
            "init" => ["/sbin/init", "/usr/sbin/init", "/usr/lib/systemd/systemd"]
                .iter()
                .map(|p| p.to_string())
                .collect(),
            "kernel" => [
                "/boot/vmlinuz*",
                "/boot/Image",
                "/boot/kernel*",
                "/usr/lib/modules",
            ]
            .iter()
            .map(|p| p.to_string())
            .collect(),
            _ => Vec::new(),
        };
        let path_ok = find_path(&alt.system_paths).or_else(|| {
            if builtin_paths.is_empty() {
                None
            } else {
                find_path(&builtin_paths)
            }
        });

        let found = if let Some(p) = pkg_ok {
            Some(format!("{} (registry)", p))
        } else if let Some(p) = bin_ok {
            Some(format!("{} (system)", p))
        } else {
            path_ok.clone()
        };

        match found {
            Some(what) => alt_found.push((group.clone(), what)),
            None => alt_missing.push((group.clone(), alt.packages.clone())),
        }
    }

    let total_problems = direct_missing.len() + alt_missing.len();

    if !show {
        if total_problems == 0 {
            print!(" [1/7] Essential packages ... ");
            println!(
                "{}",
                format!(
                    "ok ({} direct + {} groups)",
                    essentials.len(),
                    essential_cfg.alternatives.len()
                )
                .green()
            );
        } else {
            print!(" [1/7] Essential packages ... ");
            println!(
                "{}",
                format!(
                    "{} direct missing, {} group missing",
                    direct_missing.len(),
                    alt_missing.len()
                )
                .yellow()
            );
            for (name, _tier) in &direct_missing {
                println!("         {} {}", "·".dimmed(), name.cyan());
            }
            for (group, pkgs) in &alt_missing {
                println!(
                    "         {} [{} ({})]",
                    "·".dimmed(),
                    group.cyan(),
                    pkgs.join(" | ")
                );
            }
        }
    } else {
        println!(" [1/7] Essential packages");
        if !direct_found.is_empty() || !direct_missing.is_empty() {
            println!("       Direct:");
            for (name, _tier, where_) in &direct_found {
                println!(
                    "         {} {}  {}",
                    "✓".green(),
                    name.cyan(),
                    where_.dimmed()
                );
            }
            for (name, _tier) in &direct_missing {
                println!(
                    "         {} {}  {}",
                    "✗".red(),
                    name.cyan(),
                    "NOT FOUND".red()
                );
                println!(
                    "             searched: /usr/bin/{}, /bin/{}, ...",
                    name, name
                );
                println!("             hint: cit install {}", name);
            }
        }
        if !alt_found.is_empty() || !alt_missing.is_empty() {
            println!("       Alternatives:");
            for (group, what) in &alt_found {
                println!(
                    "         {} {}  {}",
                    "✓".green(),
                    group.cyan(),
                    format!("found: {}", what).dimmed()
                );
            }
            for (group, pkgs) in &alt_missing {
                println!(
                    "         {} {}  {}",
                    "✗".red(),
                    group.cyan(),
                    "NOT FOUND".red()
                );
                println!("             tried: {}", pkgs.join(" | "));
                let alt = essential_cfg.alternatives.get(group);
                if let Some(a) = alt {
                    if !a.system_paths.is_empty() {
                        println!("             searched: {}", a.system_paths.join(", "));
                    }
                }
                println!("             hint: install one of: {}", pkgs.join(", "));
            }
        }
    }

    problems += total_problems;

    print!(" [2/7] Registry valid ... ");
    std::io::stdout().flush().unwrap();
    let files = reg.current_files();
    let packages = reg.installed_packages();
    println!(
        "{}",
        format!("ok ({} files, {} packages)", files.len(), packages.len()).green()
    );

    print!(" [3/7] Symlinks ... ");
    std::io::stdout().flush().unwrap();
    let mut bin_dirs = vec![
        PathBuf::from("/usr/bin"),
        PathBuf::from(format!("{}/.local/bin", home)),
    ];
    bin_dirs.sort();
    bin_dirs.dedup();
    let mut broken_symlinks = 0;
    for bin_dir in &bin_dirs {
        let Ok(entries) = fs::read_dir(bin_dir) else {
            continue;
        };
        let system_dir = bin_dir == Path::new("/usr/bin");
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(target) = fs::read_link(&path) {
                // System directories contain native symlinks unrelated to CIT;
                // only legacy per-user launcher links are checked.
                if !system_dir && !target.exists() {
                    broken_symlinks += 1;
                }
                continue;
            }
            // Scoped launchers are regular files; check their `exec` target.
            // Skip large binaries so checking /usr/bin stays cheap.
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > 64 * 1024 {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&path) {
                if content.starts_with("#!/bin/sh") && content.contains("Generated by CIT") {
                    match launcher_target(&content) {
                        Some(target) if Path::new(&target).exists() => {}
                        Some(_) => broken_symlinks += 1,
                        None => {}
                    }
                }
            }
        }
    }
    if broken_symlinks == 0 {
        println!("{}", "ok".green());
    } else {
        println!("{}", format!("{} broken", broken_symlinks).yellow());
        problems += broken_symlinks;
    }

    print!(" [4/7] LD_LIBRARY_PATH ... ");
    std::io::stdout().flush().unwrap();
    let env_path = format!("{}/.citadel_env.sh", home);
    if let Ok(content) = fs::read_to_string(&env_path) {
        if content.contains("LD_LIBRARY_PATH") {
            if content.contains("/glibc/usr/lib")
                || content.contains("/libgcc/usr/lib")
                || content.contains("/libstdc++/usr/lib")
            {
                println!(
                    "{}",
                    "dangerous (contains glibc/libgcc/libstdc++)".red().bold()
                );
                println!("         {} fix: rm ~/.citadel_env.sh", "·".dimmed());
                problems += 1;
            } else {
                println!("{}", "ok".green());
            }
        } else {
            println!("{}", "no LD_LIBRARY_PATH (ok if no libs)".dimmed());
        }
    } else {
        println!("{}", "missing (ok if no packages)".dimmed());
    }

    print!(" [5/7] Repository cache ... ");
    std::io::stdout().flush().unwrap();
    let cache_dir = "/citadel/cache/repos";
    let cache_count = if let Ok(entries) = fs::read_dir(cache_dir) {
        entries.flatten().count()
    } else {
        0
    };
    if cache_count > 0 {
        println!("{}", format!("ok ({} repos)", cache_count).green());
    } else {
        println!("{}", "empty (run: cit refresh-repos)".yellow());
    }

    print!(" [6/7] Orphaned auto packages ... ");
    std::io::stdout().flush().unwrap();
    let latest = latest_packages(packages.clone());
    let needed = needed_packages(&latest);
    let orphans: Vec<_> = latest
        .values()
        .filter(|p| p.reason == "auto" && !needed.contains(&p.name))
        .collect();
    if orphans.is_empty() {
        println!("{}", "ok".green());
    } else {
        println!(
            "{}",
            format!("{} orphaned (run: cit autoremove)", orphans.len()).yellow()
        );
    }

    print!(" [7/7] Missing files from registry ... ");
    std::io::stdout().flush().unwrap();
    let mut missing_files = 0;
    let current_files = reg.current_files();
    for f in &current_files {
        if f.is_symlink {
            continue;
        }
        if f.path.starts_with("/citadel/backups") {
            continue;
        }
        if !std::path::Path::new(&f.path).exists() {
            missing_files += 1;
        }
    }
    if missing_files == 0 {
        println!("{}", "ok".green());
    } else {
        println!("{}", format!("{} missing", missing_files).yellow());
        problems += missing_files;
    }

    println!();
    if problems == 0 {
        println!("{}", ":: All checks passed.".green().bold());
    } else {
        println!(
            "{}",
            format!(":: {} problem(s) found.", problems).yellow().bold()
        );
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needed_packages_follows_dependencies() {
        use crate::registry::PackageEntry;
        use std::collections::HashMap;

        let root = std::env::temp_dir().join(format!("cit-needs-{}", std::process::id()));
        let app = root.join("app");
        let lib = root.join("lib");
        let orphan = root.join("orphan");
        for dir in [&app, &lib, &orphan] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(app.join(".PKGINFO"), "depend = lib\n").unwrap();
        std::fs::write(lib.join(".PKGINFO"), "").unwrap();
        std::fs::write(orphan.join(".PKGINFO"), "").unwrap();

        let make = |name: &str, path: &std::path::Path, reason: &str| PackageEntry {
            name: name.to_string(),
            version: "1.0".to_string(),
            repo: "test".to_string(),
            tier: 0,
            path: path.to_string_lossy().to_string(),
            installed_at: 0,
            reason: reason.to_string(),
            alt: false,
        };
        let mut latest = HashMap::new();
        latest.insert("app".to_string(), make("app", &app, "explicit"));
        latest.insert("lib".to_string(), make("lib", &lib, "auto"));
        latest.insert("orphan".to_string(), make("orphan", &orphan, "auto"));

        let needed = needed_packages(&latest);
        assert!(needed.contains("lib"));
        assert!(!needed.contains("orphan"));
        assert!(!needed.contains("app"));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sizes_parse_back_to_bytes() {
        assert_eq!(size_to_bytes(Some("51.98 KiB")), (51.98 * 1024.0) as u64);
        assert_eq!(
            size_to_bytes(Some("1.5 MiB")),
            (1.5 * 1024.0 * 1024.0) as u64
        );
        assert_eq!(size_to_bytes(Some("12 B")), 12);
        assert_eq!(size_to_bytes(None), 0);
        assert_eq!(size_to_bytes(Some("bad")), 0);
    }

    #[test]
    fn table_cells_are_padded_and_truncated() {
        assert_eq!(cell("hi", 4), "hi  ");
        assert_eq!(cell("abcdef", 4), "abc…");
    }

    #[test]
    fn launcher_target_parses_exec_line() {
        let script = "#!/bin/sh\n\
                      # Generated by CIT for demo-1.0.\n\
                      LD_LIBRARY_PATH='/x/lib'\n\
                      export LD_LIBRARY_PATH\n\
                      exec '/citadel/alt/demo/usr/bin/demo' \"$@\"\n";
        assert_eq!(
            launcher_target(script).as_deref(),
            Some("/citadel/alt/demo/usr/bin/demo")
        );
        assert_eq!(launcher_target("#!/bin/sh\necho hi\n"), None);
    }
}
