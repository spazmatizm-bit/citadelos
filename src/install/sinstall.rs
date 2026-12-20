//! Source builds (`cit sinstall`).
//!
//! A build produces a normal `.citpkg`, which is then installed through the
//! same tier/hook/registry machinery as a binary package.  That keeps source
//! installs from growing a second install path.
//!
//! `sinstall` accepts a local ebuild/PKGBUILD/source directory *or* a package
//! name resolved from a configured source repository (`[source/aur]`,
//! `[source/gentoo]`).  Named installs build dependencies recursively and
//! cache the resulting `.citpkg` artifacts.

use colored::*;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::citpkg::manifest::{Citpkg, DepsSection, PackageSection};
use crate::config::{Config, SourceRepoConfig};

/// Options shared by the ebuild, PKGBUILD and generic builders.
pub struct BuildOptions {
    pub noconfirm: bool,
    pub build_dir: Option<PathBuf>,
    pub keep_build: bool,
    pub jobs: usize,
    pub eclass_dir: Option<PathBuf>,
    pub use_flags: Vec<String>,
    /// Run test phases when the recipe defines them.
    pub test: bool,
    /// Explicit Manifest file for ebuild distfile verification.
    pub manifest: Option<PathBuf>,
    /// Do not build or install dependencies.
    pub no_deps: bool,
    /// Build dependencies from source even when a binary is available.
    pub prefer_source: bool,
    /// Ignore cached `.citpkg` artifacts.
    pub rebuild: bool,
    /// Override the artifact cache directory.
    pub cache_dir: Option<PathBuf>,
}

impl BuildOptions {
    pub fn workdir_for(&self, name: &str) -> PathBuf {
        let base = self
            .build_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("/tmp/cit-build"));
        base.join(format!("{}-{}", name, std::process::id()))
    }
}

/// The result of a successful source build.
pub struct BuildResult {
    pub name: String,
    pub version: String,
    pub release: String,
    pub license: String,
    pub description: String,
    pub homepage: String,
    pub source: String,
    pub runtime_deps: Vec<String>,
    /// Directory containing `data/` (and optionally `hooks/`).
    pub pkg_root: PathBuf,
    /// Ready-to-run Cit hooks, keyed by phase (`post-install`, …).
    pub hooks: Vec<(String, String)>,
    pub workdir: PathBuf,
}

/// A recipe ready to build.
#[derive(Debug, Clone)]
enum Recipe {
    Pkgbuild(PathBuf),
    Ebuild(PathBuf),
    Generic(PathBuf),
}

/// A resolved source package (local or from a source repository).
#[derive(Debug, Clone)]
struct Resolved {
    recipe: Recipe,
    name: String,
    version: String,
    deps: Vec<String>,
    /// Source repository label (`aur`, `gentoo`, …) for cache grouping.
    source_repo: String,
    /// Extra eclass directory fetched for this recipe.
    eclass_dir: Option<PathBuf>,
    /// Temporary directory holding a fetched remote recipe.
    temp_dir: Option<PathBuf>,
}

/// One source repository that can provide a requested name.
#[derive(Debug, Clone)]
struct SourceCandidate {
    source: SourceRepoConfig,
    display: String,
    version: String,
    description: String,
    kind: CandidateKind,
}

#[derive(Debug, Clone)]
enum CandidateKind {
    Aur(crate::source::aur::AurPackage),
    Gentoo(crate::source::gentoo::GentooPackage),
}

struct Plan {
    done: HashSet<String>,
    stack: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn source_install(
    target: &str,
    repo: Option<&str>,
    _tier: Option<u8>,
    noconfirm: bool,
    _alt: bool,
    build_dir: Option<&str>,
    keep_build: bool,
    jobs: usize,
    eclass_dir: Option<&str>,
    use_flags: Vec<String>,
    no_deps: bool,
    prefer_source: bool,
    rebuild: bool,
    cache_dir: Option<&str>,
    test: bool,
    manifest: Option<&str>,
) {
    if !crate::citadel::is_root() {
        if let Err(e) = crate::citadel::escalate(&[]) {
            eprintln!("{} {}", "error:".red().bold(), e);
            return;
        }
    }

    let opts = BuildOptions {
        noconfirm,
        build_dir: build_dir.map(PathBuf::from),
        keep_build,
        jobs: jobs.max(1),
        eclass_dir: eclass_dir.map(PathBuf::from),
        use_flags,
        test,
        manifest: manifest.map(PathBuf::from),
        no_deps,
        prefer_source,
        rebuild,
        cache_dir: cache_dir.map(PathBuf::from),
    };

    let resolved = match resolve_target(target, repo, &opts) {
        Ok(resolved) => resolved,
        Err(e) => {
            eprintln!("{} {}", "error:".red().bold(), e);
            return;
        }
    };

    let mut plan = Plan {
        done: HashSet::new(),
        stack: Vec::new(),
    };
    if let Err(e) = install_resolved(&resolved, &opts, &mut plan, true) {
        eprintln!("{} {}", "error:".red().bold(), e);
    }
}

/// Resolve a local path or a package name into a buildable recipe.
fn resolve_target(
    target: &str,
    repo: Option<&str>,
    opts: &BuildOptions,
) -> Result<Resolved, String> {
    let target_path = Path::new(target);
    if target_path.is_file() {
        if target_path.extension().and_then(|e| e.to_str()) == Some("ebuild") {
            return local_ebuild(target_path, opts);
        }
        if target_path.file_name().and_then(|n| n.to_str()) == Some("PKGBUILD") {
            return local_pkgbuild(target_path);
        }
        return Err(format!(
            "{} is not an ebuild or PKGBUILD; pass an ebuild, a PKGBUILD, or a source directory",
            target
        ));
    }

    if target_path.is_dir() {
        let pkgbuild = target_path.join("PKGBUILD");
        if pkgbuild.is_file() {
            return local_pkgbuild(&pkgbuild);
        }
        if let Some(ebuild) = find_ebuild(target_path) {
            return local_ebuild(&ebuild, opts);
        }
        let name = target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("source")
            .to_string();
        return Ok(Resolved {
            recipe: Recipe::Generic(target_path.to_path_buf()),
            name,
            version: "1.0".to_string(),
            deps: Vec::new(),
            source_repo: "local".to_string(),
            eclass_dir: None,
            temp_dir: None,
        });
    }

    resolve_named(target, repo, opts)
}

fn local_pkgbuild(pkgbuild: &Path) -> Result<Resolved, String> {
    let meta = super::pkgbuild::read_metadata(pkgbuild)?;
    let deps = super::pkgbuild::runtime_dependencies(&meta);
    Ok(Resolved {
        recipe: Recipe::Pkgbuild(pkgbuild.to_path_buf()),
        name: if meta.name.is_empty() {
            "source".to_string()
        } else {
            meta.name.clone()
        },
        version: if meta.version.is_empty() {
            "1.0".to_string()
        } else {
            meta.version.clone()
        },
        deps,
        source_repo: "local".to_string(),
        eclass_dir: None,
        temp_dir: None,
    })
}

fn local_ebuild(ebuild: &Path, opts: &BuildOptions) -> Result<Resolved, String> {
    let meta = super::ebuild::read_metadata(ebuild, opts.eclass_dir.as_deref(), &opts.use_flags)?;
    let (name, version, _revision) = ebuild_identity(ebuild);
    let mut deps = meta.runtime_dep_atoms();
    for dep in meta.build_dep_atoms() {
        if !deps.contains(&dep) {
            deps.push(dep);
        }
    }
    Ok(Resolved {
        recipe: Recipe::Ebuild(ebuild.to_path_buf()),
        name,
        version,
        deps,
        source_repo: "local".to_string(),
        eclass_dir: opts.eclass_dir.clone(),
        temp_dir: None,
    })
}

/// Resolve a package name through configured source repositories.
fn resolve_named(name: &str, repo: Option<&str>, opts: &BuildOptions) -> Result<Resolved, String> {
    let config = Config::load();
    let mut sources: Vec<SourceRepoConfig> = config
        .sources
        .into_iter()
        .filter(|source| source.enabled != Some(false))
        .collect();

    if let Some(wanted) = repo {
        // An explicit --repo is authoritative: do not fall through to another
        // source if the requested one cannot provide the package.
        if let Some(pos) = sources.iter().position(|s| s.name == wanted) {
            let source = sources.remove(pos);
            sources = vec![source];
        } else if config.repos.iter().any(|r| r.name == wanted) {
            return Err(format!(
                "'{}' is a binary repository; --repo for sinstall must name a [source/…] entry",
                wanted
            ));
        } else {
            return Err(format!(
                "unknown source repository '{}' (configured: {})",
                wanted,
                sources
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    } else if name.contains('/') {
        // `category/package` is a Gentoo atom; try Gentoo first.
        if let Some(pos) = sources.iter().position(|s| s.source_type == "gentoo") {
            let source = sources.remove(pos);
            sources.insert(0, source);
        }
    }

    if sources.is_empty() {
        return Err(
            "no source repositories are enabled in ~/.cit.conf; add [source/aur] or [source/gentoo]"
                .to_string(),
        );
    }

    let mut candidates = Vec::new();
    let mut errors = Vec::new();
    for source in &sources {
        match probe_source(name, source) {
            Ok(Some(candidate)) => candidates.push(candidate),
            Ok(None) => {}
            Err(e) => errors.push(format!("{}: {}", source.name, e)),
        }
    }

    if candidates.is_empty() {
        return Err(format!(
            "cannot resolve '{}' from any source repository:\n  {}",
            name,
            errors.join("\n  ")
        ));
    }

    let candidate = if candidates.len() == 1 {
        candidates.remove(0)
    } else {
        choose_candidate(name, candidates, opts)?
    };

    match candidate.kind {
        CandidateKind::Aur(pkg) => {
            let repo = crate::source::aur::AurRepo::new(&candidate.source.url);
            resolve_aur_pkg(&repo, &candidate.source, opts, &pkg)
        }
        CandidateKind::Gentoo(pkg) => {
            let repo = crate::source::gentoo::GentooRepo::new(
                &candidate.source.url,
                candidate.source.path.as_deref(),
            );
            resolve_gentoo_pkg(&repo, &candidate.source, opts, &pkg)
        }
    }
}

/// Look up a name in one source repository without fetching its recipe.
fn probe_source(name: &str, source: &SourceRepoConfig) -> Result<Option<SourceCandidate>, String> {
    match source.source_type.as_str() {
        "aur" => {
            // AUR package names never contain a slash, so a Gentoo atom is not
            // worth an RPC round trip.
            if name.contains('/') {
                return Err(format!(
                    "'{}' is a Gentoo atom, not an AUR package name",
                    name
                ));
            }
            let repo = crate::source::aur::AurRepo::new(&source.url);
            let pkg = repo.resolve(name)?;
            Ok(Some(SourceCandidate {
                source: source.clone(),
                display: pkg.name.clone(),
                version: pkg.version.clone(),
                description: pkg.description.clone(),
                kind: CandidateKind::Aur(pkg),
            }))
        }
        "gentoo" => {
            let repo = crate::source::gentoo::GentooRepo::new(&source.url, source.path.as_deref());
            let pkg = repo.resolve(name)?;
            Ok(Some(SourceCandidate {
                source: source.clone(),
                display: format!("{}/{}", pkg.category, pkg.name),
                version: pkg.full_version(),
                description: String::new(),
                kind: CandidateKind::Gentoo(pkg),
            }))
        }
        other => Err(format!("unsupported source type '{}'", other)),
    }
}

/// Numbered source selection, mirroring the binary-install repository prompt.
fn choose_candidate(
    name: &str,
    mut candidates: Vec<SourceCandidate>,
    opts: &BuildOptions,
) -> Result<SourceCandidate, String> {
    if opts.noconfirm {
        let first = candidates.remove(0);
        println!(
            "{} '{}' is provided by {} source repositories; using '{}' (pass --repo to choose)",
            "::".bold(),
            name.cyan(),
            candidates.len() + 1,
            first.source.name.cyan()
        );
        return Ok(first);
    }

    println!();
    println!(
        "{}",
        format!(
            ":: {} is available in {} source repositories:",
            name,
            candidates.len()
        )
        .bold()
    );
    println!();

    let src_w = candidates
        .iter()
        .map(|c| c.source.name.len())
        .max()
        .unwrap_or(10)
        .max(10);
    let pkg_w = candidates
        .iter()
        .map(|c| format!("{}-{}", c.display, c.version).len())
        .max()
        .unwrap_or(20)
        .max(20);

    for (i, candidate) in candidates.iter().enumerate() {
        let pkg = format!("{}-{}", candidate.display, candidate.version);
        let description = truncate_chars(&candidate.description, 60);
        if description.is_empty() {
            println!(
                "   {}) {:<src_w$}  {:<pkg_w$}",
                i + 1,
                candidate.source.name,
                pkg,
                src_w = src_w,
                pkg_w = pkg_w
            );
        } else {
            println!(
                "   {}) {:<src_w$}  {:<pkg_w$}  {}",
                i + 1,
                candidate.source.name,
                pkg,
                description.dimmed(),
                src_w = src_w,
                pkg_w = pkg_w
            );
        }
    }

    print!("\nEnter a number (default=1): ");
    use std::io::Write;
    std::io::stdout().flush().unwrap();
    let mut input = String::new();
    let _ = std::io::stdin().read_line(&mut input);
    let n = input.trim().parse::<usize>().unwrap_or(1);
    let idx = if n < 1 || n > candidates.len() {
        0
    } else {
        n - 1
    };
    println!();
    let chosen = candidates.remove(idx);
    println!(
        "{} using {} ({})",
        "::".blue().bold(),
        chosen.source.name.cyan(),
        chosen.display.cyan()
    );
    Ok(chosen)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn resolve_aur_pkg(
    repo: &crate::source::aur::AurRepo,
    source: &SourceRepoConfig,
    opts: &BuildOptions,
    pkg: &crate::source::aur::AurPackage,
) -> Result<Resolved, String> {
    let dest = recipe_dir("aur", &pkg.name)?;
    let dir = repo.fetch(pkg, &dest)?;
    let pkgbuild = dir.join("PKGBUILD");
    if !pkgbuild.is_file() {
        return Err(format!("AUR package {} has no PKGBUILD", pkg.name));
    }
    let meta = super::pkgbuild::read_metadata(&pkgbuild)?;
    let mut deps = super::pkgbuild::runtime_dependencies(&meta);
    // RPC metadata also lists dependencies for split packages.
    for dep in pkg.all_dependencies() {
        if !deps.contains(&dep) {
            deps.push(dep);
        }
    }
    let _ = opts;
    Ok(Resolved {
        recipe: Recipe::Pkgbuild(pkgbuild),
        name: if meta.name.is_empty() {
            pkg.name.clone()
        } else {
            meta.name.clone()
        },
        version: if meta.version.is_empty() {
            pkg.version.clone()
        } else {
            meta.version.clone()
        },
        deps,
        source_repo: source.name.clone(),
        eclass_dir: None,
        temp_dir: dest.parent().map(Path::to_path_buf),
    })
}

fn resolve_gentoo_pkg(
    repo: &crate::source::gentoo::GentooRepo,
    source: &SourceRepoConfig,
    opts: &BuildOptions,
    pkg: &crate::source::gentoo::GentooPackage,
) -> Result<Resolved, String> {
    let dest = recipe_dir("gentoo", &pkg.name)?;
    let ebuild = repo.fetch(pkg, &dest)?;

    // Fetch eclasses the ebuild inherits that are not bundled with CIT.
    let eclass_dir = dest.join("eclass");
    fs::create_dir_all(&eclass_dir).map_err(|e| e.to_string())?;
    let bundled = dest.join("bundled");
    super::eclasses::materialize(&bundled)?;
    crate::source::gentoo::fetch_missing_eclasses(repo, &ebuild, &eclass_dir, &bundled)?;

    let meta = super::ebuild::read_metadata(&ebuild, Some(&eclass_dir), &opts.use_flags)?;
    let mut deps = meta.runtime_dep_atoms();
    for dep in meta.build_dep_atoms() {
        if !deps.contains(&dep) {
            deps.push(dep);
        }
    }
    let (_, version, _revision) = ebuild_identity(&ebuild);
    Ok(Resolved {
        recipe: Recipe::Ebuild(ebuild),
        name: pkg.name.clone(),
        version,
        deps,
        source_repo: source.name.clone(),
        eclass_dir: Some(eclass_dir),
        temp_dir: dest.parent().map(Path::to_path_buf),
    })
}

/// Build a recipe and install it, after installing its dependencies.
fn install_resolved(
    resolved: &Resolved,
    opts: &BuildOptions,
    plan: &mut Plan,
    confirm: bool,
) -> Result<(), String> {
    if plan.done.contains(&resolved.name) {
        return Ok(());
    }
    if plan.stack.iter().any(|n| n == &resolved.name) {
        return Err(format!(
            "dependency cycle detected: {} -> {}",
            plan.stack.join(" -> "),
            resolved.name
        ));
    }
    plan.stack.push(resolved.name.clone());

    if !opts.no_deps {
        for dep in &resolved.deps {
            let dep_name = dep.rsplit('/').next().unwrap_or(dep.as_str());
            if crate::source::is_installed(dep_name) {
                continue;
            }
            // A `category/package` atom comes from a Gentoo recipe.  A binary
            // package with the same bare name is not necessarily the same
            // package, so only name-only atoms use the binary fallback.
            let binary_ok = !dep.contains('/');
            if !opts.prefer_source
                && binary_ok
                && crate::repo::find_package_exact(dep_name).is_some()
            {
                println!(
                    "{} installing binary dependency {}",
                    "::".blue().bold(),
                    dep.cyan()
                );
                crate::install::install_package(dep_name, None, "none", true, false);
                if crate::source::is_installed(dep_name) {
                    continue;
                }
            }

            println!(
                "{} building source dependency {}",
                "::".blue().bold(),
                dep.cyan()
            );
            let hint = if resolved.source_repo == "local" {
                None
            } else {
                Some(resolved.source_repo.as_str())
            };
            let dep_resolved = resolve_named(dep, hint, opts)?;
            install_resolved(&dep_resolved, opts, plan, false)?;
        }
    }

    plan.stack.pop();

    // Cache lookup before building.
    if !opts.rebuild {
        if let Some(cached) = cached_artifact(resolved, opts) {
            println!(
                "{} using cached {}",
                "::".blue().bold(),
                cached.display().to_string().dimmed()
            );
            if confirm {
                confirm_install(resolved, opts)?;
            }
            crate::citpkg::install_local_citpkg(&cached.to_string_lossy(), true)?;
            plan.done.insert(resolved.name.clone());
            cleanup_recipe(resolved);
            return Ok(());
        }
    }

    let result = build_recipe(resolved, opts)?;

    if confirm && !confirm_install(&result, opts)? {
        if !opts.keep_build {
            let _ = fs::remove_dir_all(&result.workdir);
        }
        cleanup_recipe(resolved);
        return Ok(());
    }

    let citpkg = package_to_cache(&result, opts, &resolved.source_repo)?;
    crate::citpkg::install_local_citpkg(&citpkg.to_string_lossy(), true)?;

    if !opts.keep_build {
        let _ = fs::remove_dir_all(&result.workdir);
    }
    plan.done.insert(resolved.name.clone());
    cleanup_recipe(resolved);
    Ok(())
}

fn cleanup_recipe(resolved: &Resolved) {
    if let Some(dir) = &resolved.temp_dir {
        let _ = fs::remove_dir_all(dir);
    }
}

fn build_recipe(resolved: &Resolved, opts: &BuildOptions) -> Result<BuildResult, String> {
    match &resolved.recipe {
        Recipe::Pkgbuild(path) => super::pkgbuild::build(path, opts),
        Recipe::Ebuild(path) => {
            let mut local = clone_options(opts);
            if let Some(dir) = &resolved.eclass_dir {
                local.eclass_dir = Some(dir.clone());
            }
            super::ebuild::build(path, &local)
        }
        Recipe::Generic(path) => build_generic(path, opts),
    }
}

fn clone_options(opts: &BuildOptions) -> BuildOptions {
    BuildOptions {
        noconfirm: opts.noconfirm,
        build_dir: opts.build_dir.clone(),
        keep_build: opts.keep_build,
        jobs: opts.jobs,
        eclass_dir: opts.eclass_dir.clone(),
        use_flags: opts.use_flags.clone(),
        test: opts.test,
        manifest: opts.manifest.clone(),
        no_deps: opts.no_deps,
        prefer_source: opts.prefer_source,
        rebuild: opts.rebuild,
        cache_dir: opts.cache_dir.clone(),
    }
}

fn confirm_install(resolved: &impl InstallInfo, opts: &BuildOptions) -> Result<bool, String> {
    if opts.noconfirm {
        return Ok(true);
    }
    print!(
        "\n{} {} {} — proceed with install? [Y/n]: ",
        "::".blue().bold(),
        resolved.name().cyan(),
        resolved.version().green()
    );
    use std::io::Write;
    std::io::stdout().flush().unwrap();
    let mut input = String::new();
    std::io::stdin()
        .read_line(&mut input)
        .map_err(|e| e.to_string())?;
    let ans = input.trim().to_lowercase();
    if ans == "n" || ans == "no" {
        println!("{}", "Cancelled.".yellow());
        return Ok(false);
    }
    Ok(true)
}

trait InstallInfo {
    fn name(&self) -> &str;
    fn version(&self) -> &str;
}

impl InstallInfo for BuildResult {
    fn name(&self) -> &str {
        &self.name
    }
    fn version(&self) -> &str {
        &self.version
    }
}

impl InstallInfo for Resolved {
    fn name(&self) -> &str {
        &self.name
    }
    fn version(&self) -> &str {
        &self.version
    }
}

fn find_ebuild(dir: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ebuild"))
        .collect();
    candidates.sort();
    if candidates.len() == 1 {
        return candidates.pop();
    }
    // Prefer the ebuild named after the directory (repo/category/pkg/pkg-1.0.ebuild).
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    candidates.into_iter().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with(&format!("{}-", name)))
            .unwrap_or(false)
    })
}

fn ebuild_identity(ebuild: &Path) -> (String, String, String) {
    let stem = ebuild
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("package");
    let dir_name = ebuild
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or(stem);
    super::ebuild::split_stem(stem, dir_name)
}

fn recipe_dir(kind: &str, name: &str) -> Result<PathBuf, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "cit-source-{}-{}-{}",
        std::process::id(),
        stamp,
        sanitize(name)
    ));
    let dir = base.join(kind);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    Ok(dir)
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn source_cache_dir(opts: &BuildOptions) -> PathBuf {
    if let Some(dir) = &opts.cache_dir {
        return dir.clone();
    }
    let preferred = crate::citadel::cache_dir().join("source");
    if fs::create_dir_all(&preferred).is_ok() {
        let probe = preferred.join(".cit-write-test");
        if fs::write(&probe, b"").is_ok() {
            let _ = fs::remove_file(&probe);
            return preferred;
        }
    }
    crate::citadel::home().join(".cache/cit/source")
}

fn cached_artifact(resolved: &Resolved, opts: &BuildOptions) -> Option<PathBuf> {
    let dir = source_cache_dir(opts).join(sanitize(&resolved.source_repo));
    let prefix = format!(
        "{}-{}-",
        sanitize(&resolved.name),
        sanitize(&resolved.version)
    );
    let arch_suffix = format!("-{}.citpkg", crate::arch::canonical());
    let entries = fs::read_dir(&dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&prefix) || !name.ends_with(&arch_suffix) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if best.as_ref().map(|(t, _)| modified > *t).unwrap_or(true) {
            best = Some((modified, entry.path()));
        }
    }
    best.map(|(_, path)| path)
}

fn package_to_cache(
    result: &BuildResult,
    opts: &BuildOptions,
    source_repo: &str,
) -> Result<PathBuf, String> {
    let pkg_root = &result.pkg_root;
    let data = pkg_root.join("data");
    if !data.is_dir() {
        return Err(
            "build produced no files (src_install/package did not install anything)".to_string(),
        );
    }

    if !result.hooks.is_empty() {
        let hooks_dir = pkg_root.join("hooks");
        fs::create_dir_all(&hooks_dir).map_err(|e| format!("cannot create hooks dir: {}", e))?;
        for (phase, script) in &result.hooks {
            fs::write(hooks_dir.join(format!("{}.sh", phase)), script)
                .map_err(|e| format!("cannot write {} hook: {}", phase, e))?;
        }
    }

    let manifest = Citpkg {
        package: PackageSection {
            name: result.name.clone(),
            version: result.version.clone(),
            release: result.release.clone(),
            arch: crate::arch::canonical().to_string(),
            license: result.license.clone(),
            description: result.description.clone(),
            homepage: result.homepage.clone(),
            maintainer: "cit sinstall".to_string(),
            build_date: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            source: result.source.clone(),
            source_url: String::new(),
            source_sha256: String::new(),
            suffix: "local".to_string(),
        },
        tiers: Default::default(),
        dependencies: DepsSection {
            runtime: result.runtime_deps.clone(),
            ..Default::default()
        },
        namespaces: Default::default(),
        cgroups: None,
        hooks: None,
        services: None,
        files: Default::default(),
    };

    let manifest_path = pkg_root.join("CITPKG");
    manifest
        .save(&manifest_path.to_string_lossy())
        .map_err(|e| format!("cannot write CITPKG: {}", e))?;

    let built = result.workdir.join(format!(
        "{}-{}-{}.citpkg",
        result.name, result.version, result.release
    ));
    crate::citpkg::build::build_from_dir(&pkg_root.to_string_lossy(), &built.to_string_lossy())?;

    // Store a copy in the source artifact cache. A read-only cache is not a
    // build failure: the package was still built and can be installed.
    let cache_dir = source_cache_dir(opts).join(sanitize(source_repo));
    let _ = fs::create_dir_all(&cache_dir);
    let cached = cache_dir.join(format!(
        "{}-{}-{}-{}.citpkg",
        sanitize(&result.name),
        sanitize(&result.version),
        sanitize(&result.release),
        crate::arch::canonical()
    ));
    if fs::copy(&built, &cached).is_ok() {
        let _ = fs::remove_file(&built);
        return Ok(cached);
    }
    Ok(built)
}

fn build_generic(dir: &Path, opts: &BuildOptions) -> Result<BuildResult, String> {
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("source")
        .to_string();
    let workdir = opts.workdir_for(&name);
    if workdir.exists() {
        fs::remove_dir_all(&workdir).map_err(|e| format!("cannot clear build dir: {}", e))?;
    }
    let pkg_root = workdir.join("pkg");
    let data = pkg_root.join("data");
    fs::create_dir_all(&data).map_err(|e| format!("cannot create build dir: {}", e))?;

    let jobs = opts.jobs.max(1);
    let script = if dir.join("configure").is_file() {
        format!(
            "set -e\n./configure --prefix=/usr --libdir=/usr/lib --sysconfdir=/etc --localstatedir=/var\nmake -j{jobs}\nmake DESTDIR='{d}' install\n",
            jobs = jobs,
            d = data.display()
        )
    } else if dir.join("CMakeLists.txt").is_file() {
        format!(
            "set -e\ncmake -S . -B build -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release\ncmake --build build --parallel {jobs}\nDESTDIR='{d}' cmake --install build\n",
            jobs = jobs,
            d = data.display()
        )
    } else if dir.join("meson.build").is_file() {
        format!(
            "set -e\nmeson setup build --prefix=/usr --buildtype=release\nninja -C build\nDESTDIR='{d}' ninja -C build install\n",
            d = data.display()
        )
    } else if dir.join("Cargo.toml").is_file() {
        format!(
            "set -e\ncargo build --release --offline 2>/dev/null || cargo build --release\nmkdir -p '{d}/usr/bin'\nfind target/release -maxdepth 1 -type f -perm -111 -exec cp {{}} '{d}/usr/bin/' \\;\n",
            d = data.display()
        )
    } else if dir.join("go.mod").is_file() {
        format!(
            "set -e\nmkdir -p '{d}/usr/bin'\ngo build -o '{d}/usr/bin/{name}' .\n",
            d = data.display(),
            name = name
        )
    } else if dir.join("Makefile").is_file() || dir.join("GNUmakefile").is_file() {
        format!(
            "set -e\nmake -j{jobs}\nmake DESTDIR='{d}' PREFIX=/usr install\n",
            jobs = jobs,
            d = data.display()
        )
    } else {
        return Err(format!(
            "no build system found in {} (expected configure, CMakeLists.txt, meson.build, Cargo.toml, go.mod or Makefile)",
            dir.display()
        ));
    };

    let script_path = workdir.join("build.sh");
    fs::write(&script_path, &script).map_err(|e| format!("cannot write build script: {}", e))?;

    println!(
        "\n{} building {} from {}",
        "::".blue().bold(),
        name.cyan(),
        dir.display()
    );
    let status = std::process::Command::new("bash")
        .arg(&script_path)
        .current_dir(dir)
        .status()
        .map_err(|e| format!("cannot run build: {}", e))?;
    if !status.success() {
        return Err(format!("build failed with status {}", status));
    }

    Ok(BuildResult {
        name,
        version: "1.0".to_string(),
        release: "1".to_string(),
        license: String::new(),
        description: "Built from source by cit sinstall".to_string(),
        homepage: String::new(),
        source: dir.to_string_lossy().to_string(),
        runtime_deps: Vec::new(),
        pkg_root,
        hooks: Vec::new(),
        workdir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(noconfirm: bool) -> BuildOptions {
        BuildOptions {
            noconfirm,
            build_dir: None,
            keep_build: false,
            jobs: 1,
            eclass_dir: None,
            use_flags: Vec::new(),
            test: false,
            manifest: None,
            no_deps: false,
            prefer_source: false,
            rebuild: false,
            cache_dir: None,
        }
    }

    fn candidate(source: &str) -> SourceCandidate {
        SourceCandidate {
            source: SourceRepoConfig {
                name: source.to_string(),
                url: "https://example.invalid".to_string(),
                source_type: "aur".to_string(),
                enabled: Some(true),
                path: None,
                branch: None,
            },
            display: "hello".to_string(),
            version: "1.0".to_string(),
            description: "test package".to_string(),
            kind: CandidateKind::Aur(crate::source::aur::AurPackage::default()),
        }
    }

    #[test]
    fn noconfirm_selects_the_first_source() {
        let chosen = choose_candidate(
            "hello",
            vec![candidate("aur"), candidate("gentoo")],
            &opts(true),
        )
        .unwrap();
        assert_eq!(chosen.source.name, "aur");
    }

    #[test]
    fn descriptions_are_truncated() {
        assert_eq!(truncate_chars("short", 10), "short");
        let long = "x".repeat(80);
        let cut = truncate_chars(&long, 10);
        assert_eq!(cut.chars().count(), 10);
        assert!(cut.ends_with('…'));
    }
}
