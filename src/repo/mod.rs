pub mod apk;
pub mod arch;
pub mod deb;
pub mod index;
pub mod rpm;
pub mod xbps;

pub use index::{Index, IndexPackage, RepoMeta};

use crate::config::{Config, RepoConfig};
use colored::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

type RepoPackages = Arc<Vec<Package>>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub repo: String,
    pub size: Option<String>,
    pub license: Option<String>,
    pub dependencies: Vec<String>,
    /// Virtual names this package provides (e.g. `init-logind`, `libfoo.so=1`).
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub filename: Option<String>,
    /// Expected SHA-256 of the package file, when the repository index
    /// provides one. Used to verify remote downloads.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Package groups this package belongs to (e.g. `lxqt`).
    #[serde(default)]
    pub groups: Vec<String>,
    /// Names this package conflicts with (including `!name` entries).
    #[serde(default)]
    pub conflicts: Vec<String>,
}

impl Package {}

static REPO_CACHE: OnceLock<Mutex<HashMap<String, RepoPackages>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, RepoPackages>> {
    REPO_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str) -> Option<RepoPackages> {
    cache().lock().ok()?.get(key).cloned()
}

fn cache_insert(key: String, packages: RepoPackages) {
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key, packages);
    }
}

fn cache_clear() {
    if let Ok(mut guard) = cache().lock() {
        guard.clear();
    }
}

fn cache_is_empty() -> bool {
    cache().lock().map(|guard| guard.is_empty()).unwrap_or(true)
}

fn cache_snapshot() -> Vec<RepoPackages> {
    cache()
        .lock()
        .map(|guard| guard.values().cloned().collect())
        .unwrap_or_default()
}

fn cache_counts() -> HashMap<String, usize> {
    cache()
        .lock()
        .map(|guard| {
            guard
                .iter()
                .map(|(key, packages)| (key.clone(), packages.len()))
                .collect()
        })
        .unwrap_or_default()
}

/// Populate the in-memory cache from every enabled repository, once.
fn ensure_cache_loaded() {
    if !cache_is_empty() {
        return;
    }
    let config = Config::load();
    for repo in config.repos {
        if repo.enabled == Some(true) {
            load_repo_packages(&repo, false);
        }
    }
}

struct SearchHit {
    name: String,
    version: String,
    repo: String,
    size: String,
    license: String,
    exact: bool,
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

pub fn search_packages(pattern: &str) {
    let mut results: Vec<SearchHit> = Vec::new();
    let pattern_lower = pattern.to_lowercase();

    // 1. index.toml (citadel/core)
    let local_index = load_local_index();
    for (name, pkg) in &local_index.packages {
        if name.to_lowercase().contains(&pattern_lower)
            || pkg.description.to_lowercase().contains(&pattern_lower)
        {
            results.push(SearchHit {
                name: name.clone(),
                version: format!("{}-{}", pkg.version, pkg.release),
                repo: "citadel/core".to_string(),
                size: format_size_index(pkg.size),
                license: pkg.license.clone(),
                exact: name.eq_ignore_ascii_case(pattern),
            });
        }
    }

    if !local_index.packages.is_empty() {
        println!(
            "{}",
            format!(
                "  ✓ citadel/core loaded {} packages (index.toml)",
                local_index.packages.len()
            )
            .dimmed()
        );
    }

    // 2. Arch/Debian/Fedora/...
    let config = Config::load();
    if cache_is_empty() {
        for repo in config.repos {
            if repo.enabled == Some(true) {
                load_repo_packages(&repo, false);
            }
        }
    } else {
        let cached = cache_counts();
        for repo in &config.repos {
            if repo.enabled != Some(true) {
                continue;
            }
            let cache_key = format!("{}_{}", repo.name, repo.repo_type);
            let count = cached.get(&cache_key).copied().unwrap_or(0);
            if count > 0 {
                println!(
                    "{}",
                    format!("  ✓ {} loaded {} packages (cached)", repo.name, count).dimmed()
                );
            }
        }
    }

    for packages in cache_snapshot() {
        for pkg in packages.iter() {
            if pkg.name.to_lowercase().contains(&pattern_lower) {
                results.push(SearchHit {
                    name: pkg.name.clone(),
                    version: pkg.version.clone(),
                    repo: pkg.repo.clone(),
                    size: pkg.size.clone().unwrap_or_else(|| "???".to_string()),
                    license: pkg.license.clone().unwrap_or_else(|| "Unknown".to_string()),
                    exact: pkg.name.eq_ignore_ascii_case(pattern),
                });
            }
        }
    }

    if results.is_empty() {
        println!(
            "
{}",
            format!("No packages found for '{}'", pattern).red()
        );
        return;
    }

    // Exact matches first, then citadel/core, then alphabetical.
    results.sort_by(|a, b| {
        b.exact
            .cmp(&a.exact)
            .then_with(|| {
                let a_local = a.repo.starts_with("citadel/");
                let b_local = b.repo.starts_with("citadel/");
                b_local.cmp(&a_local)
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.repo.cmp(&b.repo))
    });

    let name_w = results
        .iter()
        .map(|r| r.name.chars().count())
        .max()
        .unwrap_or(4)
        .clamp(4, 40);
    let ver_w = results
        .iter()
        .map(|r| r.version.chars().count())
        .max()
        .unwrap_or(7)
        .clamp(7, 24);
    let repo_w = results
        .iter()
        .map(|r| r.repo.chars().count())
        .max()
        .unwrap_or(4)
        .clamp(4, 20);
    let size_w = results
        .iter()
        .map(|r| r.size.chars().count())
        .max()
        .unwrap_or(4)
        .max(4);

    let noun = if results.len() == 1 {
        "package"
    } else {
        "packages"
    };
    println!();
    println!(
        "{}",
        format!(":: Found {} {} matching '{}'", results.len(), noun, pattern).bold()
    );
    println!();
    println!(
        "  {:<3}  {:<name_w$}  {:<ver_w$}  {:<repo_w$}  {:>size_w$}  LICENSE",
        "#",
        "NAME",
        "VERSION",
        "REPOSITORY",
        "SIZE",
        name_w = name_w,
        ver_w = ver_w,
        repo_w = repo_w,
        size_w = size_w
    );

    for (i, hit) in results.iter().enumerate() {
        let name = cell(&hit.name, name_w);
        let version = cell(&hit.version, ver_w);
        let repo = cell(&hit.repo, repo_w);
        let name = if hit.exact {
            name.cyan().bold()
        } else {
            name.cyan()
        };
        println!(
            "  {:<3}  {}  {}  {}  {:>size_w$}  {}",
            i + 1,
            name,
            version.green(),
            repo.yellow(),
            hit.size,
            hit.license.dimmed(),
            size_w = size_w
        );
    }

    println!();
    println!("{}", "  Install with: cit install <name>".dimmed());
}

pub fn exact_by_repo(
    packages: &[Package],
    name: &str,
) -> std::collections::BTreeMap<String, Package> {
    let mut map = std::collections::BTreeMap::new();
    for pkg in packages {
        if pkg.name == name {
            map.entry(pkg.repo.clone()).or_insert(pkg.clone());
        }
    }
    map
}

pub fn packages_in_repo(packages: &[Package], repo_name: &str) -> Vec<Package> {
    packages
        .iter()
        .filter(|p| p.repo == repo_name)
        .cloned()
        .collect()
}

pub fn find_all_packages(pkgname: &str) -> Vec<Package> {
    let mut result: Vec<Package> = Vec::new();

    // 1. Сначала — index.toml (citadel/core)
    let local_index = load_local_index();
    for (name, pkg) in &local_index.packages {
        if name == pkgname || name.contains(pkgname) {
            result.push(index_pkg_to_package(name, pkg, "citadel/core"));
        }
    }

    // 2. Потом — старый путь (Arch/Debian/Fedora)
    ensure_cache_loaded();

    let mut exact: Vec<Package> = Vec::new();
    let mut prefixed: Vec<Package> = Vec::new();
    let mut contains: Vec<Package> = Vec::new();

    for packages in cache_snapshot() {
        for pkg in packages.iter() {
            if pkg.name == pkgname {
                exact.push(pkg.clone());
            } else if pkg.name.starts_with(&format!("{}-", pkgname))
                || pkg.name.starts_with(&format!("{}_", pkgname))
            {
                prefixed.push(pkg.clone());
            } else if pkg.name.contains(pkgname) {
                contains.push(pkg.clone());
            }
        }
    }

    for v in [&mut exact, &mut prefixed, &mut contains] {
        v.sort_by(|a, b| a.repo.cmp(&b.repo).then(a.name.cmp(&b.name)));
    }

    // Добавляем к index-результатам (без дубликатов)
    for p in exact.into_iter().chain(prefixed).chain(contains) {
        if !result.iter().any(|r| r.name == p.name && r.repo == p.repo) {
            result.push(p);
        }
    }

    result
}

/// Return every package that belongs to the named package group.
///
/// Arch and CachyOS expose desktop environments as groups (`lxqt`, `xfce4`,
/// `xfce4-goodies`) rather than single packages. The image builder and
/// `citstrap` already expand groups; `cit install` needs the same view.
pub fn find_group_members(group: &str) -> Vec<Package> {
    ensure_cache_loaded();

    let mut result: Vec<Package> = Vec::new();
    for packages in cache_snapshot() {
        for pkg in packages.iter() {
            if pkg.groups.iter().any(|candidate| candidate == group)
                && !result
                    .iter()
                    .any(|existing| existing.name == pkg.name && existing.repo == pkg.repo)
            {
                result.push(pkg.clone());
            }
        }
    }
    result.sort_by(|a, b| a.repo.cmp(&b.repo).then(a.name.cmp(&b.name)));
    result
}

/// Find a package that provides a virtual name (`sh`, `libgl`, `jack`, …).
///
/// Arch dependency metadata often names a capability instead of the package
/// that ships it. Prefer a provider from the same repository, then the same
/// distribution, then any configured repository.
pub fn find_package_providing(
    pkgname: &str,
    repo: Option<&str>,
    distro: Option<&str>,
) -> Option<Package> {
    ensure_cache_loaded();

    let mut matches: Vec<Package> = Vec::new();
    for packages in cache_snapshot() {
        for pkg in packages.iter() {
            let provides = pkg.provides.iter().any(|provide| {
                provide
                    .split(['=', '<', '>'])
                    .next()
                    .unwrap_or(provide)
                    .trim()
                    == pkgname
            });
            if provides {
                matches.push(pkg.clone());
            }
        }
    }
    matches.sort_by(|a, b| a.repo.cmp(&b.repo).then(a.name.cmp(&b.name)));

    if let Some(repo) = repo {
        if let Some(pkg) = matches.iter().find(|pkg| pkg.repo == repo) {
            return Some(pkg.clone());
        }
    }
    if let Some(distro) = distro {
        let prefix = format!("{}/", distro);
        if let Some(pkg) = matches.iter().find(|pkg| pkg.repo.starts_with(&prefix)) {
            return Some(pkg.clone());
        }
    }
    matches.into_iter().next()
}

pub fn find_package_exact(pkgname: &str) -> Option<Package> {
    // Сначала — index.toml
    let local_index = load_local_index();
    if let Some(pkg) = local_index.find(pkgname) {
        return Some(index_pkg_to_package(pkgname, pkg, "citadel/core"));
    }

    // Потом — старый путь
    ensure_cache_loaded();

    for packages in cache_snapshot() {
        for pkg in packages.iter() {
            if pkg.name == pkgname {
                return Some(pkg.clone());
            }
        }
    }

    None
}

pub fn find_package_in_repo(pkgname: &str, repo_name: &str) -> Option<Package> {
    // Сначала — index.toml (только если repo_name == citadel/core)
    if repo_name == "citadel/core" || repo_name.starts_with("citadel/") {
        let local_index = load_local_index();
        if let Some(pkg) = local_index.find(pkgname) {
            return Some(index_pkg_to_package(pkgname, pkg, "citadel/core"));
        }
    }

    // Старый путь
    ensure_cache_loaded();

    for packages in cache_snapshot() {
        for pkg in packages.iter() {
            if pkg.repo == repo_name && pkg.name == pkgname {
                return Some(pkg.clone());
            }
        }
    }

    None
}

pub fn find_package_in_distro(pkgname: &str, distro: &str) -> Option<Package> {
    ensure_cache_loaded();

    let prefix = format!("{}/", distro);
    for packages in cache_snapshot() {
        for pkg in packages.iter() {
            if pkg.repo.starts_with(&prefix) && pkg.name == pkgname {
                return Some(pkg.clone());
            }
        }
    }
    None
}

/// Load the named repositories, in the order given, and return one flat list.
///
/// Used by `citstrap`, which resolves a dependency closure against a specific
/// repository set instead of every repository the user has configured.
pub fn packages_from_repos(names: &[&str], force: bool) -> Vec<Package> {
    let config = Config::load();
    // A hand-written config may not list the repositories the installer
    // needs. Fall back to the shipped defaults so `citstrap` still works on a
    // long-lived machine with a minimal `~/.cit.conf`.
    let defaults = Config::default_repos();
    let mut packages = Vec::new();
    for name in names {
        let repo = config
            .repos
            .iter()
            .find(|repo| repo.name == *name)
            .or_else(|| defaults.iter().find(|repo| repo.name == *name));
        let Some(repo) = repo else {
            eprintln!("  \u{26a0} repository '{}' is not configured", name);
            continue;
        };
        packages.extend(load_repo_packages(repo, force));
    }
    packages
}

/// Load package metadata for one explicit repository.
///
/// `citstrap` and `cit-mk` use this to resolve a package set that is not
/// necessarily the user's full `~/.cit.conf`.
pub fn load_repo_packages(repo: &RepoConfig, force: bool) -> Vec<Package> {
    let cache_key = format!("{}_{}", repo.name, repo.repo_type);

    if let Some(packages) = cache_get(&cache_key) {
        return (*packages).clone();
    }

    let disk_path = format!("/citadel/cache/repos/{}.json", repo.name.replace("/", "_"));
    let ttl_secs: u64 = 24 * 3600;
    let refresh = force || std::env::args().any(|a| a == "--refresh" || a == "-S");
    let no_cache = std::env::args().any(|a| a == "--no-cache");
    let offline = std::env::var("CIT_OFFLINE")
        .map(|value| value == "1" || value == "true")
        .unwrap_or(false);

    let load_disk = |path: &str, max_age: Option<u64>| -> Option<Vec<Package>> {
        let meta = std::fs::metadata(path).ok()?;
        if let Some(limit) = max_age {
            let age = meta.modified().ok()?.elapsed().ok()?;
            if age.as_secs() >= limit {
                return None;
            }
        }
        let content = std::fs::read_to_string(path).ok()?;
        let packages: Vec<Package> = serde_json::from_str(&content).ok()?;
        if packages.is_empty() {
            return None;
        }
        Some(packages)
    };
    if offline || !refresh || no_cache {
        if let Some(packages) = load_disk(&disk_path, if offline { None } else { Some(ttl_secs) }) {
            let count = packages.len();
            cache_insert(cache_key, Arc::new(packages.clone()));
            println!(
                "{}",
                format!("  ✓ {} loaded {} packages (disk cache)", repo.name, count).dimmed()
            );
            return packages;
        }
    }

    use indicatif::{ProgressBar, ProgressStyle};

    let pb = ProgressBar::new(0);
    let style =
        ProgressStyle::with_template("  {msg:30} [{bar:20}] {percent:>3}%  {bytes_per_sec}")
            .unwrap()
            .progress_chars("=>-");
    pb.set_style(style);
    pb.set_message(repo.name.clone());

    let mut packages = match repo.repo_type.as_str() {
        "arch" => match arch::load_arch_repo(repo, Some(&pb)) {
            Ok(p) => p,
            Err(e) => {
                pb.suspend(|| {
                    eprintln!("  \u{26a0} Failed to load arch repo {}: {}", repo.name, e);
                });
                Vec::new()
            }
        },
        "deb" => match deb::load_deb_repo(repo, Some(&pb)) {
            Ok(p) => p,
            Err(e) => {
                pb.suspend(|| {
                    eprintln!("  \u{26a0} Failed to load deb repo {}: {}", repo.name, e);
                });
                Vec::new()
            }
        },
        "rpm" => match rpm::load_rpm_repo(repo, Some(&pb)) {
            Ok(p) => p,
            Err(e) => {
                pb.suspend(|| {
                    eprintln!("  \u{26a0} Failed to load rpm repo {}: {}", repo.name, e);
                });
                Vec::new()
            }
        },
        "apk" => match apk::load_apk_repo(repo, Some(&pb)) {
            Ok(p) => p,
            Err(e) => {
                pb.suspend(|| {
                    eprintln!("  \u{26a0} Failed to load apk repo {}: {}", repo.name, e);
                });
                Vec::new()
            }
        },
        "xbps" => match xbps::load_xbps_repo(repo, Some(&pb)) {
            Ok(p) => p,
            Err(e) => {
                pb.suspend(|| {
                    eprintln!("  \u{26a0} Failed to load xbps repo {}: {}", repo.name, e);
                });
                Vec::new()
            }
        },
        _ => {
            pb.finish_and_clear();
            println!("  \u{26a0} Unknown repo type: {}", repo.repo_type);
            Vec::new()
        }
    };

    // A mirror outage should not make an otherwise cached repository look
    // empty. Fall back to the last successful index instead.
    if packages.is_empty() && !offline {
        if let Some(stale) = load_disk(&disk_path, None) {
            pb.suspend(|| {
                eprintln!(
                    "  \u{26a0} {}: using the stale disk cache ({} packages)",
                    repo.name,
                    stale.len()
                );
            });
            packages = stale;
        }
    }

    if packages.is_empty() {
        pb.finish_and_clear();
    } else {
        let elapsed = pb.elapsed();
        let secs = elapsed.as_secs_f64();
        let bytes = pb.position() as f64;
        let speed = if secs > 0.0 { bytes / secs } else { 0.0 };
        let speed_str = if speed > 1024.0 * 1024.0 {
            format!("{:.2} MiB/s", speed / 1024.0 / 1024.0)
        } else if speed > 1024.0 {
            format!("{:.2} KiB/s", speed / 1024.0)
        } else {
            format!("{:.0} B/s", speed)
        };
        pb.finish_and_clear();

        let cached = !force
            && std::path::Path::new(&disk_path).exists()
            && std::fs::metadata(&disk_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .map(|age| age.as_secs() < ttl_secs)
                .unwrap_or(false);

        if cached {
            println!(
                "{}",
                format!(
                    "  \u{2713} {} loaded {} packages (cached)",
                    repo.name,
                    packages.len()
                )
                .dimmed()
            );
        } else {
            println!(
                "{}",
                format!(
                    "  \u{2713} {} loaded {} packages  ({})",
                    repo.name,
                    packages.len(),
                    speed_str
                )
                .dimmed()
            );
        }
    }

    if !packages.is_empty() {
        if let Ok(json) = serde_json::to_string(&packages) {
            let _ = std::fs::create_dir_all("/citadel/cache/repos");
            let _ = std::fs::write(&disk_path, json);
        }
    }

    cache_insert(cache_key, Arc::new(packages.clone()));
    packages
}

pub fn refresh_repos(only_repo: Option<&str>, force: bool) {
    let config = Config::load();

    let repos: Vec<&RepoConfig> = config
        .repos
        .iter()
        .filter(|r| r.enabled == Some(true))
        .filter(|r| only_repo.is_none_or(|name| r.name == name))
        .collect();

    if repos.is_empty() {
        println!("{}", "No repositories to refresh".yellow());
        return;
    }

    println!();
    println!("{}", ":: Refreshing repository caches...".bold());
    println!();

    cache_clear();

    if force {
        for repo in &repos {
            let path = format!("/citadel/cache/repos/{}.json", repo.name.replace("/", "_"));
            let _ = std::fs::remove_file(&path);
        }
    }

    let mut refreshed = 0;
    for repo in &repos {
        let _ = load_repo_packages(repo, force);
        refreshed += 1;
    }

    println!();
    println!(
        "{}",
        format!(":: {} repositories refreshed.", refreshed)
            .green()
            .bold()
    );
}

// ═══════════════════════════════════════════════════════════
// ИНТЕГРАЦИЯ С INDEX.TOML
// ═══════════════════════════════════════════════════════════

pub fn load_local_index() -> Index {
    // 1. Сначала — локальный citadel/core (env, /citadel/core или ~/Documents/...)
    if let Some(dir) = crate::citadel::core_repo_dir() {
        let local = dir.join("index.toml");
        if local.exists() {
            if let Ok(idx) = Index::load(&local) {
                return idx;
            }
        }
    }

    // 2. Потом — кэш /citadel/cache/repos/*.toml
    let cache_dir = "/citadel/cache/repos";
    let mut merged = Index {
        repo: RepoMeta {
            name: "citadel/merged".to_string(),
            arch: crate::arch::canonical().to_string(),
            updated: 0,
        },
        packages: std::collections::BTreeMap::new(),
    };

    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "toml") {
                if let Ok(idx) = Index::load(&path) {
                    for (name, pkg) in idx.packages {
                        merged.packages.entry(name).or_insert(pkg);
                    }
                }
            }
        }
    }

    merged
}

fn index_pkg_to_package(name: &str, ip: &IndexPackage, repo: &str) -> Package {
    Package {
        name: name.to_string(),
        version: format!("{}-{}", ip.version, ip.release),
        repo: repo.to_string(),
        size: Some(format_size_index(ip.size)),
        license: if ip.license.is_empty() {
            None
        } else {
            Some(ip.license.clone())
        },
        dependencies: ip.depends.clone(),
        provides: ip.provides.clone(),
        filename: Some(ip.filename.clone()),
        sha256: Some(ip.sha256.clone()).filter(|s| !s.trim().is_empty()),
        groups: Vec::new(),
        conflicts: Vec::new(),
    }
}

fn format_size_index(bytes: u64) -> String {
    if bytes > 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / 1024.0 / 1024.0 / 1024.0)
    } else if bytes > 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / 1024.0 / 1024.0)
    } else if bytes > 1024 {
        format!("{:.2} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::cell;

    #[test]
    fn cells_are_padded_to_width() {
        assert_eq!(cell("hi", 4), "hi  ");
    }

    #[test]
    fn cells_are_truncated_with_an_ellipsis() {
        assert_eq!(cell("abcdef", 4), "abc…");
        assert_eq!(cell("abcdef", 6), "abcdef");
    }
}
