//! `cit-mk iso` — declarative image composer.
//!
//! Resolves a package closure from one or more `.citpkg` repositories, stages a
//! flat root, generates system configuration, and packs a rootfs or a bootable
//! ISO. It never runs package hooks on the host and never shells out to a
//! foreign package manager.

use crate::spec::{Format, ImageSpec, KernelSection, UsersSection};
use crate::{
    expand_path, now_ts, package_noun, sha256_file, Index, IndexPackage, RepoMeta, TempDir,
};
use anyhow::{anyhow, bail, Context, Result};
use colored::*;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub struct IsoOptions {
    pub spec: PathBuf,
    pub check: bool,
    pub lock: Option<PathBuf>,
    pub locked: bool,
    pub force: bool,
    pub output: Option<PathBuf>,
    pub jobs: Option<usize>,
}

// ═══════════════════════════════════════════════════════════════════════════
// Repository catalog and resolution
// ═══════════════════════════════════════════════════════════════════════════

enum RepoSource {
    /// A directory containing `.citpkg` files and `index.toml`.
    Local(PathBuf),
    /// A native repository (for example an Artix `system` repository).
    Remote { url: String, kind: String },
    /// A source-build collection (AUR, Gentoo, PKGBUILD, ebuild) configured
    /// for `cit` inside the image; never staged as a binary package.
    Source,
}

struct Repo {
    name: String,
    priority: i64,
    /// Only packages that live in this distribution's own repositories are
    /// staged into the image. The other repositories in the spec are
    /// configured in `/etc/cit.conf` for `cit` inside the image.
    stage: bool,
    source: RepoSource,
}

/// Metadata shared by citpkg and native packages.
#[derive(Clone, Debug)]
struct PackageMeta {
    version: String,
    release: String,
    filename: String,
    sha256: String,
    size: u64,
    depends: Vec<String>,
    provides: Vec<String>,
    conflicts: Vec<String>,
}

impl PackageMeta {
    fn from_index(pkg: &IndexPackage) -> Self {
        Self {
            version: pkg.version.clone(),
            release: pkg.release.clone(),
            filename: pkg.filename.clone(),
            sha256: pkg.sha256.trim_start_matches("sha256:").to_string(),
            size: pkg.size,
            depends: pkg.depends.clone(),
            provides: pkg.provides.clone(),
            conflicts: pkg.conflicts.clone(),
        }
    }

    fn from_native(pkg: &cit::repo::Package) -> Self {
        let filename = pkg.filename.clone().unwrap_or_default();
        Self {
            version: pkg.version.clone(),
            release: String::new(),
            filename,
            // Arch databases prefix digests with `sha256:`.
            sha256: pkg
                .sha256
                .as_deref()
                .unwrap_or_default()
                .trim_start_matches("sha256:")
                .to_string(),
            size: pkg.size.as_deref().map(parse_size).unwrap_or(0),
            depends: pkg.dependencies.clone(),
            provides: pkg.provides.clone(),
            conflicts: pkg.conflicts.clone(),
        }
    }
}

impl From<&PackageMeta> for IndexPackage {
    fn from(meta: &PackageMeta) -> Self {
        Self {
            version: meta.version.clone(),
            release: meta.release.clone(),
            filename: meta.filename.clone(),
            sha256: meta.sha256.clone(),
            size: meta.size,
            tier: 0,
            description: String::new(),
            homepage: String::new(),
            license: String::new(),
            depends: meta.depends.clone(),
            provides: meta.provides.clone(),
            conflicts: meta.conflicts.clone(),
        }
    }
}

/// Parse the human-readable sizes produced by the repository parsers
/// (`1.23 MiB`) back into bytes for the lockfile.
fn parse_size(text: &str) -> u64 {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let value: f64 = text[..split].trim().parse().unwrap_or(0.0);
    let unit = text[split..].trim().to_ascii_lowercase();
    let multiplier = match unit.as_str() {
        "gib" | "gb" | "g" => 1024.0 * 1024.0 * 1024.0,
        "mib" | "mb" | "m" => 1024.0 * 1024.0,
        "kib" | "kb" | "k" => 1024.0,
        _ => 1.0,
    };
    (value * multiplier) as u64
}

#[derive(Clone, Debug)]
struct Candidate {
    repo_idx: usize,
    name: String,
    pkg: PackageMeta,
}

struct Catalog {
    repos: Vec<Repo>,
    by_name: BTreeMap<String, Vec<Candidate>>,
    by_provides: BTreeMap<String, Vec<Candidate>>,
}

fn load_catalog(spec: &ImageSpec, base: &Path) -> Result<Catalog> {
    let mut repos = Vec::new();
    let mut by_name: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    let mut by_provides: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    let mut by_fallback: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    let mut by_fallback_provides: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();

    // The image is assembled from one distribution family: the `[distro]`
    // named in the spec, or the first non-source repository's name prefix
    // (`artix/system` -> `artix`). Other repositories are still written to
    // /etc/cit.conf so `cit` can reach them inside the image, but their
    // packages are not mixed into the staged rootfs.
    let primary_prefix: String = match &spec.image.distro {
        Some(distro) if !distro.trim().is_empty() => distro.trim().to_string(),
        _ => spec
            .repos
            .iter()
            .filter(|(_, repo)| repo.enabled && repo.kind != "source")
            .max_by_key(|(_, repo)| repo.priority)
            .and_then(|(name, _)| name.split('/').next())
            .unwrap_or("")
            .to_string(),
    };

    for (name, rspec) in &spec.repos {
        if !rspec.enabled {
            continue;
        }

        let (source, packages): (RepoSource, Vec<(String, PackageMeta)>) = if rspec.kind == "citpkg"
        {
            let dir = resolve_repo(&rspec.url, base)?;
            let index_path = dir.join("index.toml");
            if !index_path.is_file() {
                bail!(
                    "repository '{}' has no index.toml at {}; run `cit-mk index --repo {}` first",
                    name,
                    index_path.display(),
                    dir.display()
                );
            }
            let index = load_index(&index_path)?;
            let packages = index
                .packages
                .iter()
                .map(|(pkg_name, pkg)| (pkg_name.clone(), PackageMeta::from_index(pkg)))
                .collect();
            (RepoSource::Local(dir), packages)
        } else if rspec.kind == "source" {
            // Source build collections (AUR, Gentoo, PKGBUILD, ebuild) are
            // installed inside the image with `cit`; they are written to
            // /etc/cit.conf but are not binary package providers.
            (RepoSource::Source, Vec::new())
        } else if matches!(rspec.kind.as_str(), "arch" | "deb" | "rpm" | "xbps" | "apk") {
            let native_kind = match rspec.kind.as_str() {
                "apk" => "apk",
                "deb" => "deb",
                "rpm" => "rpm",
                "xbps" => "xbps",
                _ => "arch",
            };
            let repo_url = if native_kind == "arch" {
                if std::env::var_os("CIT_MK_DEBUG").is_some() {
                    eprintln!("DBG arch_repo_url({:?}, {:?})", rspec.url, name);
                }
                match arch_repo_url(&rspec.url, name) {
                    Some(url) => url,
                    None => bail!(
                        "repository '{}' has no {}.db index at {}",
                        name,
                        name.rsplit('/').next().unwrap_or(name),
                        rspec.url
                    ),
                }
            } else {
                rspec.url.clone()
            };
            let repo_config = cit::config::RepoConfig {
                name: name.clone(),
                url: repo_url,
                repo_type: native_kind.to_string(),
                enabled: Some(true),
                suite: rspec.suite.clone(),
                distro: rspec.distro.clone(),
                version: rspec.version.clone(),
            };
            let packages = cit::repo::load_repo_packages(&repo_config, true);
            if packages.is_empty() {
                bail!(
                    "repository '{}' returned no package metadata from {}",
                    name,
                    rspec.url
                );
            }
            let packages = packages
                .iter()
                .map(|pkg| (pkg.name.clone(), PackageMeta::from_native(pkg)))
                .collect();
            (
                RepoSource::Remote {
                    url: rspec.url.clone(),
                    kind: native_kind.to_string(),
                },
                packages,
            )
        } else {
            bail!(
                "repository '{}' has unsupported type '{}'",
                name,
                rspec.kind
            );
        };

        let idx = repos.len();
        repos.push(Repo {
            name: name.clone(),
            priority: rspec.priority,
            stage: !matches!(source, RepoSource::Source),
            source,
        });

        // Packages from outside the staged distribution family stay in the
        // catalog (so `cit` inside the image can reach them) but are only
        // picked when no staged repository has the package.
        if !name.starts_with(&primary_prefix) {
            for (pkg_name, meta) in packages {
                if rspec
                    .ignore
                    .iter()
                    .any(|pattern| matches_pattern(&pkg_name, pattern))
                {
                    continue;
                }
                if !rspec.only.is_empty()
                    && !rspec
                        .only
                        .iter()
                        .any(|pattern| matches_pattern(&pkg_name, pattern))
                {
                    continue;
                }
                let candidate = Candidate {
                    repo_idx: idx,
                    name: pkg_name.clone(),
                    pkg: meta,
                };
                by_fallback
                    .entry(pkg_name)
                    .or_default()
                    .push(candidate.clone());
                for provide in &candidate.pkg.provides {
                    let (provided, _) = parse_dep(provide);
                    if !provided.is_empty() {
                        by_fallback_provides
                            .entry(provided)
                            .or_default()
                            .push(candidate.clone());
                    }
                }
            }
            continue;
        }
        for (pkg_name, meta) in packages {
            if rspec
                .ignore
                .iter()
                .any(|pattern| matches_pattern(&pkg_name, pattern))
            {
                continue;
            }
            if !rspec.only.is_empty()
                && !rspec
                    .only
                    .iter()
                    .any(|pattern| matches_pattern(&pkg_name, pattern))
            {
                continue;
            }
            let candidate = Candidate {
                repo_idx: idx,
                name: pkg_name.clone(),
                pkg: meta,
            };
            by_name.entry(pkg_name).or_default().push(candidate.clone());
            for provide in &candidate.pkg.provides {
                let (provided, _) = parse_dep(provide);
                if provided.is_empty() {
                    continue;
                }
                by_provides
                    .entry(provided)
                    .or_default()
                    .push(candidate.clone());
            }
        }
    }

    if repos.is_empty() {
        bail!("no enabled repositories in the spec");
    }

    // Packages only available outside the staged family are staged too when
    // a staged package depends on them and nothing in the family provides
    // them (for example an Arch package whose only provider lives in CachyOS).
    let primary_kind = spec
        .repos
        .iter()
        .filter(|(_, repo)| repo.enabled && repo.kind != "source")
        .max_by_key(|(_, repo)| repo.priority)
        .map(|(_, repo)| repo.kind.clone())
        .unwrap_or_default();
    let repo_kinds: Vec<Option<String>> = repos
        .iter()
        .map(|repo| match &repo.source {
            RepoSource::Remote { kind, .. } => Some(kind.clone()),
            _ => None,
        })
        .collect();
    let compatible = |candidate: &Candidate| -> bool {
        match &repo_kinds[candidate.repo_idx] {
            Some(kind) => primary_kind.is_empty() || kind == &primary_kind,
            None => true,
        }
    };
    for (name, candidates) in &by_fallback {
        if !by_name.contains_key(name) && !by_provides.contains_key(name) {
            let mut promoted: Vec<Candidate> = candidates
                .iter()
                .filter(|c| compatible(c))
                .cloned()
                .collect();
            if promoted.is_empty() {
                continue;
            }
            for candidate in &mut promoted {
                repos[candidate.repo_idx].stage = true;
            }
            by_name.insert(name.clone(), promoted);
        }
    }
    for (provided, candidates) in &by_fallback_provides {
        if !by_provides.contains_key(provided) && !by_name.contains_key(provided) {
            let mut promoted: Vec<Candidate> = candidates
                .iter()
                .filter(|c| compatible(c))
                .cloned()
                .collect();
            if promoted.is_empty() {
                continue;
            }
            for candidate in &mut promoted {
                repos[candidate.repo_idx].stage = true;
            }
            by_provides.insert(provided.clone(), promoted);
        }
    }

    Ok(Catalog {
        repos,
        by_name,
        by_provides,
    })
}

fn load_index(path: &Path) -> Result<Index> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

fn resolve_repo(url: &str, base: &Path) -> Result<PathBuf> {
    let raw = url.strip_prefix("file://").unwrap_or(url);
    let expanded = expand_path(raw);
    let path = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    if !path.is_dir() {
        bail!("repository path does not exist: {}", path.display());
    }
    Ok(path.canonicalize().unwrap_or(path))
}

/// `foo*` matches by prefix, everything else is exact.
fn matches_pattern(name: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        name.starts_with(prefix)
    } else {
        name == pattern
    }
}

/// Split a dependency string into its package name and optional `repo/` pin.
///
/// Handles `name`, `repo/name`, `name>=1.0`, `name (>= 1.0)` and `name:any`.
fn parse_dep(dep: &str) -> (String, Option<String>) {
    let trimmed = dep.trim();
    let end = trimmed
        .find(['<', '>', '=', ' ', '(', ':', '['])
        .unwrap_or(trimmed.len());
    let mut name = &trimmed[..end];
    let mut repo = None;
    if let Some((maybe_repo, rest)) = name.split_once('/') {
        repo = Some(maybe_repo.to_string());
        name = rest;
    }
    (name.to_string(), repo)
}

fn compare_versions(a: &str, b: &str) -> Ordering {
    let tokenize = |s: &str| {
        let mut out: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut digit = false;
        for ch in s.chars() {
            let is_digit = ch.is_ascii_digit();
            if !current.is_empty() && is_digit != digit {
                out.push(std::mem::take(&mut current));
            }
            digit = is_digit;
            if ch.is_alphanumeric() {
                current.push(ch);
            } else {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
                out.push(ch.to_string());
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
        out
    };
    let ta = tokenize(a);
    let tb = tokenize(b);
    for (x, y) in ta.iter().zip(tb.iter()) {
        let ord = match (x.parse::<u128>(), y.parse::<u128>()) {
            (Ok(nx), Ok(ny)) => nx.cmp(&ny),
            _ => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    ta.len().cmp(&tb.len())
}

fn select_candidate<'a>(
    catalog: &'a Catalog,
    name: &str,
    pin: Option<&str>,
) -> Option<&'a Candidate> {
    // A real package with the requested name always beats a virtual provider.
    // Only when no repository ships that name do we fall back to `Provides`.
    let candidates = catalog
        .by_name
        .get(name)
        .or_else(|| catalog.by_provides.get(name))?;
    let filter = |candidate: &&Candidate| match pin {
        Some(repo) => catalog.repos[candidate.repo_idx].name == repo,
        None => true,
    };
    let named = candidates
        .iter()
        .filter(filter)
        .filter(|candidate| candidate.name == name)
        .max_by(|a, b| {
            catalog.repos[a.repo_idx]
                .priority
                .cmp(&catalog.repos[b.repo_idx].priority)
                .then_with(|| compare_versions(&a.pkg.version, &b.pkg.version))
                .then_with(|| compare_versions(&a.pkg.release, &b.pkg.release))
        });
    if named.is_some() {
        return named;
    }
    candidates.iter().filter(filter).max_by(|a, b| {
        catalog.repos[a.repo_idx]
            .priority
            .cmp(&catalog.repos[b.repo_idx].priority)
            .then_with(|| compare_versions(&a.pkg.version, &b.pkg.version))
            .then_with(|| compare_versions(&a.pkg.release, &b.pkg.release))
    })
}

fn is_excluded(name: &str, excluded: &BTreeSet<String>) -> bool {
    excluded.contains(name)
}

fn resolve(
    catalog: &Catalog,
    roots: &[String],
    excluded: &BTreeSet<String>,
) -> Result<BTreeMap<String, Candidate>> {
    let mut selected: BTreeMap<String, Candidate> = BTreeMap::new();
    let mut missing: Vec<String> = Vec::new();

    // Resolve every explicitly requested root before walking dependencies.
    // Otherwise a virtual dependency can be satisfied by a package from a
    // higher-priority repository before the user's explicit choice (for
    // example `elogind-runit`) is seen.
    for root in roots {
        let (name, pin) = parse_dep(root);
        if is_excluded(&name, excluded) {
            bail!(
                "package '{}' is requested but also listed in [packages] exclude",
                name
            );
        }
        if selected.contains_key(&name)
            || selected.values().any(|candidate| {
                candidate
                    .pkg
                    .provides
                    .iter()
                    .any(|p| parse_dep(p).0 == name)
            })
        {
            continue;
        }
        match select_candidate(catalog, &name, pin.as_deref()) {
            Some(candidate) => {
                selected.insert(candidate.name.clone(), candidate.clone());
            }
            None => {
                let label = match &pin {
                    Some(repo) => format!("{} (pinned to repository '{}')", name, repo),
                    None => name.clone(),
                };
                missing.push(format!("'{}', required by 'image'", label));
            }
        }
    }

    // Now walk the dependencies of the chosen roots.
    let root_names: Vec<String> = roots.iter().map(|root| parse_dep(root).0).collect();
    for name in root_names {
        let candidate = selected
            .get(&name)
            .or_else(|| {
                selected.values().find(|candidate| {
                    candidate
                        .pkg
                        .provides
                        .iter()
                        .any(|p| parse_dep(p).0 == name)
                })
            })
            .cloned();
        if let Some(candidate) = candidate {
            for dep in &candidate.pkg.depends {
                visit(
                    catalog,
                    dep,
                    &candidate.name,
                    excluded,
                    &mut selected,
                    &mut missing,
                )?;
            }
        }
    }

    if !missing.is_empty() {
        bail!("unresolved dependencies:\n  {}", missing.join("\n  "));
    }

    for candidate in selected.values() {
        for conflict in &candidate.pkg.conflicts {
            let (name, _) = parse_dep(conflict);
            if name.is_empty() || name == candidate.name {
                continue;
            }
            for other in selected.values() {
                if other.name == candidate.name || other.name != name {
                    continue;
                }
                // An explicit dependency of the same package (a package that
                // replaces its own ancestor) is a replacement, not a conflict.
                // Virtual providers are not `other.name == name`, so
                // `base-files` providing `base` never collides with `base`.
                // A Debian package's `Conflicts: base` names a virtual it
                // replaces (`base-files`). The real collision is when the
                // other package declares the reverse conflict as well, or
                // when the conflicting name is not merely a virtual of the
                // other package. Keep the check narrow: two packages selected
                // by exact name that conflict with each other.
                // Only a mutual conflict is a hard error: package metadata
                // commonly says "X conflicts with Y" because Y is a virtual
                // X's driver replaces (`xf86-input-libinput` vs
                // `xorg-server`). Both packages naming each other is a real
                // conflict.
                let mutual = other
                    .pkg
                    .conflicts
                    .iter()
                    .any(|c| parse_dep(c).0 == candidate.name);
                if mutual {
                    bail!(
                        "package conflict: '{}' conflicts with '{}'",
                        candidate.name,
                        other.name
                    );
                }
            }
        }
    }

    Ok(selected)
}

fn visit(
    catalog: &Catalog,
    raw: &str,
    requested_by: &str,
    excluded: &BTreeSet<String>,
    selected: &mut BTreeMap<String, Candidate>,
    missing: &mut Vec<String>,
) -> Result<()> {
    let (name, pin) = parse_dep(raw);
    if name.is_empty() {
        return Ok(());
    }
    if selected.contains_key(&name)
        || selected
            .values()
            .any(|c| c.pkg.provides.iter().any(|p| parse_dep(p).0 == name))
    {
        return Ok(());
    }
    if is_excluded(&name, excluded) {
        bail!(
            "'{}' is required by '{}' but is listed in [packages] exclude",
            name,
            requested_by
        );
    }

    let candidate = match select_candidate(catalog, &name, pin.as_deref()) {
        Some(candidate) => candidate.clone(),
        None => {
            let label = match &pin {
                Some(repo) => format!("{} (pinned to repository '{}')", name, repo),
                None => name.clone(),
            };
            missing.push(format!("'{}', required by '{}'", label, requested_by));
            return Ok(());
        }
    };

    if selected.contains_key(&candidate.name) {
        return Ok(());
    }
    selected.insert(candidate.name.clone(), candidate.clone());
    for dep in &candidate.pkg.depends {
        visit(catalog, dep, &candidate.name, excluded, selected, missing)?;
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
// Staging
// ═══════════════════════════════════════════════════════════════════════════

struct Tree {
    root: PathBuf,
    /// relative path -> (signature, owning package)
    entries: BTreeMap<String, (String, String)>,
}

impl Tree {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            entries: BTreeMap::new(),
        }
    }

    fn register(&mut self, rel: &str, owner: &str, signature: &str) -> Result<()> {
        if let Some((old_signature, old_owner)) = self.entries.get(rel) {
            if old_signature != signature && !volatile_path(rel) {
                bail!(
                    "file conflict: /{} is provided by '{}' and '{}' with different content",
                    rel,
                    old_owner,
                    owner
                );
            }
            // Generated caches (info/dir, gconv-modules.cache, ...) are
            // rebuilt by install hooks; last writer wins.
            self.entries
                .insert(rel.to_string(), (signature.to_string(), owner.to_string()));
        } else {
            self.entries
                .insert(rel.to_string(), (signature.to_string(), owner.to_string()));
        }
        Ok(())
    }
}

/// Paths that package managers regenerate during installation. Two packages
/// may ship different copies without being in conflict.
fn volatile_path(rel: &str) -> bool {
    matches!(rel, "usr/share/info/dir" | "etc/ld.so.cache" | "etc/mtab")
        || rel.ends_with("/gconv-modules.cache")
        || rel.ends_with("/gschemas.compiled")
}

/// Cache for downloaded native packages. Reusing it makes repeated image
/// builds incremental and keeps the network traffic to the changed packages.
/// Arch-family repositories host the `.db` index as `<repo>.db` (for example
/// `https://host/repos/world/os/x86_64` -> `world.db`). `cit`'s Arch loader
/// guesses a few standard names only, so resolve the actual index URL once
/// and remember it as the repository URL for the download.
fn arch_repo_url(url: &str, repo_name: &str) -> Option<String> {
    let base = url.trim_end_matches('/');
    // The index is named after the repository, not the CPU architecture. Use
    // the spec's repository name (`artix/world` -> `world.db`, `arch/core` ->
    // `core.db`) and fall back to the path segment for a URL given directly.
    let path_last = base.rsplit('/').next().unwrap_or("");
    if path_last.ends_with(".db") {
        let last = base.rsplit('/').next().unwrap_or("");
        let candidates = [base.to_string(), format!("{base}/{last}")];
        return probe_arch_db(&candidates);
    }
    let name = repo_name
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(path_last);
    if name.is_empty() {
        return None;
    }
    let candidates = [
        format!("{base}/{name}.db"),
        format!("{base}/{name}.db.tar.gz"),
        format!("{base}/{name}.db.tar.zst"),
    ];
    probe_arch_db(&candidates)
}

fn probe_arch_db(candidates: &[String]) -> Option<String> {
    for candidate in candidates {
        // Mirror front-ends answer unknown paths with a 200 HTML page, so a
        // status code alone is not proof: require the archive's magic bytes.
        let probe = |args: &[&str]| -> Option<Vec<u8>> {
            let out = Command::new("curl")
                .args(args)
                .arg(candidate)
                .output()
                .ok()?;
            if out.status.success() {
                Some(out.stdout)
            } else {
                None
            }
        };
        let code = match probe(&[
            "-sL",
            "--max-time",
            "25",
            "-r",
            "0-0",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
        ]) {
            Some(bytes) => String::from_utf8_lossy(&bytes).trim().to_string(),
            None => continue,
        };
        if !(code.starts_with('2') || code == "416") {
            continue;
        }
        let Some(magic) = probe(&["-sL", "--max-time", "25", "-r", "0-3"]) else {
            continue;
        };
        let is_archive = magic.len() >= 4
            && ((magic[0] == 0x1f && magic[1] == 0x8b)
                || (magic[0] == 0x28 && magic[1] == 0xb5 && magic[2] == 0x2f && magic[3] == 0xfd)
                || (magic[0] == 0xfd && magic[1] == b'7' && magic[2] == b'z' && magic[3] == b'X'));
        if std::env::var_os("CIT_MK_DEBUG").is_some() {
            eprintln!("DBG probe {} code={} magic={:02x?}", candidate, code, magic);
        }
        if is_archive {
            // `load_repo_packages` appends `<name>.db` to whatever it is
            // given, so hand it the full index URL for the loader to detect.
            return Some(candidate.clone());
        }
    }
    None
}

fn package_cache_dir() -> PathBuf {
    cit::citadel::cache_dir().join("cit-mk-packages")
}

/// Reject filenames that would escape the cache directory.
fn cache_path(filename: &str) -> Option<PathBuf> {
    if filename.is_empty() || filename.starts_with('/') {
        return None;
    }
    let mut path = package_cache_dir();
    for component in Path::new(filename).components() {
        match component {
            Component::Normal(part) => path.push(part),
            _ => return None,
        }
    }
    Some(path)
}

fn stage_image(
    catalog: &Catalog,
    selected: &BTreeMap<String, Candidate>,
    root: &Path,
    jobs: Option<usize>,
) -> Result<Tree> {
    fs::create_dir_all(root)?;
    let mut tree = Tree::new(root.to_path_buf());

    // Fetch native packages concurrently into a shared cache; extraction
    // itself stays sequential because package contents share one tree.
    // Keying by filename deduplicates identical work across repositories.
    let remote: BTreeMap<String, (String, String)> = selected
        .values()
        .filter_map(|candidate| {
            let repo = &catalog.repos[candidate.repo_idx];
            if !repo.stage {
                return None;
            }
            match &repo.source {
                RepoSource::Remote { url, kind }
                    if matches!(kind.as_str(), "arch" | "deb" | "rpm" | "xbps" | "apk") =>
                {
                    Some((
                        candidate.pkg.filename.clone(),
                        (
                            // Arch-family filenames encode epochs as `%3A`
                            // in the database but mirrors use the literal
                            // colon; Debian pool paths keep their layout.
                            format!(
                                "{}/{}",
                                url.trim_end_matches('/'),
                                candidate
                                    .pkg
                                    .filename
                                    .replace("%3A", ":")
                                    .replace("%3a", ":")
                            ),
                            candidate.pkg.sha256.clone(),
                        ),
                    ))
                }
                _ => None,
            }
        })
        .collect();
    if !remote.is_empty() {
        use rayon::prelude::*;
        let dir = package_cache_dir();
        fs::create_dir_all(&dir)?;
        let threads = jobs
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|count| count.get())
                    .unwrap_or(1)
            })
            .max(1);
        println!(
            "{} Caching {} native {} in parallel ({} jobs)...",
            "::".bold(),
            remote.len(),
            package_noun(remote.len()),
            threads
        );
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .context("create download thread pool")?;
        let failures: Vec<String> = pool.install(|| {
            remote
                .par_iter()
                .filter_map(|(filename, (url, sha256))| {
                    let path = match cache_path(filename) {
                        Some(path) => path,
                        None => return Some(format!("unsafe package filename: {}", filename)),
                    };
                    if path.is_file()
                        && (sha256.is_empty()
                            || sha256_file(&path)
                                .map(|actual| actual.trim_start_matches("sha256:") == sha256)
                                .unwrap_or(false))
                    {
                        return None;
                    }
                    cit::fetch::download_file_with_optional_bar(url, &path.to_string_lossy(), None)
                        .err()
                        .map(|error| format!("{}: {}", url, error))
                })
                .collect()
        });
        if !failures.is_empty() {
            bail!(
                "failed to download {} package(s):\n  {}",
                failures.len(),
                failures.join("\n  ")
            );
        }
    }

    for candidate in selected.values() {
        let repo = &catalog.repos[candidate.repo_idx];
        if !repo.stage {
            continue;
        }
        let local = matches!(&repo.source, RepoSource::Local(_));
        let package_path = match &repo.source {
            RepoSource::Local(dir) => {
                let path = dir.join(&candidate.pkg.filename);
                if !path.is_file() {
                    bail!(
                        "package '{}' refers to missing file {} (re-run `cit-mk index`)",
                        candidate.name,
                        path.display()
                    );
                }
                path
            }
            RepoSource::Source => {
                bail!(
                    "package '{}' resolved to source repository '{}'",
                    candidate.name,
                    repo.name
                );
            }
            RepoSource::Remote { kind, .. } => {
                if !matches!(kind.as_str(), "arch" | "deb" | "rpm" | "xbps" | "apk") {
                    bail!(
                        "repository '{}' is type '{}'; unsupported for staging",
                        repo.name,
                        kind
                    );
                }
                if candidate.pkg.filename.is_empty() {
                    bail!(
                        "package '{}' from '{}' has no filename in its repository metadata",
                        candidate.name,
                        repo.name
                    );
                }
                let path = cache_path(&candidate.pkg.filename).ok_or_else(|| {
                    anyhow!(
                        "package '{}' from '{}' has an unsafe filename: {}",
                        candidate.name,
                        repo.name,
                        candidate.pkg.filename
                    )
                })?;
                if !path.is_file() {
                    bail!(
                        "package '{}' from '{}' was not downloaded",
                        candidate.name,
                        repo.name
                    );
                }
                path
            }
        };
        if !candidate.pkg.sha256.is_empty() {
            let actual = sha256_file(&package_path)?;
            let digest = actual.trim_start_matches("sha256:");
            if digest != candidate.pkg.sha256 {
                bail!(
                    "sha256 mismatch for {} (metadata: {}, actual: {})",
                    package_path.display(),
                    candidate.pkg.sha256,
                    digest
                );
            }
        }
        extract_package(&package_path, &candidate.name, &mut tree, local).with_context(|| {
            format!(
                "extract '{}' from {}",
                candidate.name,
                package_path.display()
            )
        })?;
    }

    Ok(tree)
}

/// The core packages install runtime libraries under `/usr/lib`, `/lib` and
/// `/lib64`, but a glibc image without `/etc/ld.so.cache` only searches
/// `/lib64:/usr/lib64`. Link every shared object into `/lib64` so dynamic
/// binaries resolve their dependencies without an `ldconfig` pass.
fn link_shared_libraries(root: &Path) -> Result<()> {
    let target = root.join("lib64");
    // glibc images without an ld.so.cache search /lib64, so make sure the
    // directory exists even if no package shipped it (musl images keep their
    // loader in /lib and simply gain an empty /lib64).
    if !target.is_dir() {
        fs::create_dir_all(&target)?;
    }
    if target.join("ld-musl-x86_64.so.1").exists() {
        return Ok(());
    }

    for dir in ["lib", "usr/lib"] {
        let source_dir = root.join(dir);
        if !source_dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&source_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if !name.to_string_lossy().contains(".so") {
                continue;
            }
            let file_type = entry.file_type()?;
            if !file_type.is_file() && !file_type.is_symlink() {
                continue;
            }
            let dest = target.join(&name);
            if fs::symlink_metadata(&dest).is_ok() {
                continue;
            }
            symlink(Path::new("/").join(dir).join(&name), &dest)?;
        }
    }

    Ok(())
}

/// True for the archive-root metadata files native Arch packages carry
/// (`.PKGINFO`, `.INSTALL`, `.MTREE`, …), but not for dotfiles in the payload.
fn rel_root_metadata(path: &Path, name: &str) -> bool {
    name.starts_with('.')
        && path
            .components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .count()
            <= 1
}

/// Extract one package into the staged tree.
///
/// `.citpkg` archives carry their payload under `data/`; native Arch packages
/// place it at the archive root and add metadata files such as `.PKGINFO`.
fn extract_package(package: &Path, owner: &str, tree: &mut Tree, strip_data: bool) -> Result<()> {
    let ext = package.extension().and_then(|e| e.to_str()).unwrap_or("");

    // Handle Debian .deb packages (which are ar archives) using system `ar` and `tar`
    if ext == "deb" {
        let temp_dir = tempfile::tempdir()?;

        // 1. Extract the .deb archive
        let status = Command::new("ar")
            .arg("x")
            .arg(package)
            .current_dir(temp_dir.path())
            .status()
            .context("failed to run `ar` to extract .deb")?;

        if !status.success() {
            bail!("ar failed to extract {}", package.display());
        }

        // 2. Find the data.tar.* file
        let data_tar = fs::read_dir(temp_dir.path())?
            .filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().starts_with("data.tar"))
            .map(|e| e.path())
            .ok_or_else(|| anyhow!("no data.tar found in {}", package.display()))?;

        // 3. Extract data.tar.* directly into the tree root using system tar
        // We use --strip-components=0 (default) and let tar handle .xz, .zst, etc.
        let status = Command::new("tar")
            .arg("-xf")
            .arg(&data_tar)
            .arg("-C")
            .arg(&tree.root)
            .status()
            .context("failed to run `tar` to extract .deb payload")?;

        if !status.success() {
            bail!("tar failed to extract payload of {}", package.display());
        }

        return Ok(());
    }

    // Handle .tar.zst (arch, xbps) and .tar.gz (apk). Alpine .apk files are
    // concatenated gzip streams (signature, control, data), so use the
    // multi-member decoder for them.
    let file = fs::File::open(package)?;
    let decoder: Box<dyn std::io::Read> = if ext == "zst" || ext == "citpkg" {
        Box::new(zstd::Decoder::new(file)?)
    } else if ext == "apk" {
        Box::new(flate2::read::MultiGzDecoder::new(file))
    } else if ext == "gz" {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        // Fallback for extensionless files (like data.tar or .tar)
        Box::new(file)
    };

    // If the file is still a tarball we need to read it
    let mut archive = tar::Archive::new(decoder);

    // Note: For a fully robust implementation, this function should inspect the
    // package extension and call cit's specific extractors (e.g., extract_deb,
    // extract_rpm) instead of assuming tar.zst. However, as a starting point,
    // this assumes the cit library has already normalized the downloaded payload
    // or that we are dealing with tarball-based formats (like arch, xbps).

    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_path_buf();
        let rel = if strip_data {
            match path.strip_prefix("data") {
                Ok(rel) => rel.to_path_buf(),
                Err(_) => continue,
            }
        } else {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            // Arch packages keep `/.PKGINFO`, `/.INSTALL`, … at the archive
            // root, and Alpine packages carry `.PKGINFO`, `.SIGN.*` and
            // script members there too. Only skip those, never dotfiles inside
            // the payload.
            if rel_root_metadata(&path, &name)
                || name.starts_with(".SIGN.")
                || (name == "APKINDEX" || name == "DESCRIPTION")
            {
                continue;
            }
            path
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let dest =
            safe_join(&tree.root, &rel).with_context(|| format!("join {} ({})", rel_str, owner))?;
        let kind = entry.header().entry_type();
        let mode = entry.header().mode().unwrap_or(0o644) & 0o7777;

        if kind.is_dir() {
            fs::create_dir_all(&dest)
                .with_context(|| format!("mkdir {} ({})", dest.display(), owner))?;
            set_mode(&dest, mode)
                .with_context(|| format!("mode {} ({})", dest.display(), owner))?;
            continue;
        }

        if kind.is_symlink() {
            let target = entry
                .link_name()?
                .ok_or_else(|| anyhow!("symlink without a target: {}", rel_str))?
                .to_path_buf();
            ensure_link_within(&tree.root, &dest, &target)?;
            tree.register(&rel_str, owner, &format!("symlink:{}", target.display()))?;
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("mkdir {} ({})", parent.display(), owner))?;
            }
            remove_existing(&dest)
                .with_context(|| format!("remove {} ({})", dest.display(), owner))?;
            symlink(&target, &dest).with_context(|| {
                format!(
                    "symlink {} -> {} ({})",
                    dest.display(),
                    target.display(),
                    owner
                )
            })?;
            continue;
        }

        if kind.is_hard_link() {
            if let Some(link) = entry.link_name()?.map(|p| p.to_path_buf()) {
                let link_rel = link.strip_prefix("data").unwrap_or(&link).to_path_buf();
                tree.register(&rel_str, owner, &format!("hardlink:{}", link_rel.display()))?;
                let source = safe_join(&tree.root, &link_rel)?;
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                remove_existing(&dest)?;
                if source.exists() && fs::hard_link(&source, &dest).is_err() {
                    fs::copy(&source, &dest)?;
                }
            }
            continue;
        }

        if !kind.is_file() {
            continue;
        }

        let mut content = Vec::new();
        entry.read_to_end(&mut content)?;
        let signature = format!("file:{}", hash_bytes(&content));
        tree.register(&rel_str, owner, &signature)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
        }
        remove_existing(&dest).with_context(|| format!("remove {} ({})", dest.display(), owner))?;
        fs::write(&dest, &content)
            .with_context(|| format!("write {} ({})", dest.display(), owner))?;
        set_mode(&dest, mode).with_context(|| format!("mode {} ({})", dest.display(), owner))?;
    }

    Ok(())
}

fn hash_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crate::hex_encode(&hasher.finalize())
}

fn remove_existing(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod {:o} {}", mode, path.display()))?;
    Ok(())
}

fn safe_join(base: &Path, rel: &Path) -> Result<PathBuf> {
    let mut out = base.to_path_buf();
    for component in rel.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => bail!("unsafe archive path: {}", rel.display()),
        }
    }
    if !out.starts_with(base) {
        bail!("unsafe archive path: {}", rel.display());
    }
    Ok(out)
}

fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => out.push("/"),
            Component::Prefix(_) => return None,
            Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
        }
    }
    Some(out)
}

/// A symlink may be absolute (interpreted inside the image root) or relative,
/// but it must never point outside of the staged root.
fn ensure_link_within(root: &Path, dest: &Path, target: &Path) -> Result<()> {
    let root_norm = normalize(root).ok_or_else(|| anyhow!("invalid image root"))?;
    let resolved = if target.is_absolute() {
        let stripped = target.strip_prefix("/").unwrap_or(target);
        root.join(stripped)
    } else {
        match dest.parent() {
            Some(parent) => parent.join(target),
            None => root.join(target),
        }
    };
    let resolved_norm =
        normalize(&resolved).ok_or_else(|| anyhow!("symlink escapes the image root"))?;
    if !resolved_norm.starts_with(&root_norm) {
        bail!(
            "symlink escapes the image root: {} -> {}",
            dest.display(),
            target.display()
        );
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
// System configuration
// ═══════════════════════════════════════════════════════════════════════════

fn write_etc(spec: &ImageSpec, root: &Path) -> Result<()> {
    for dir in [
        "etc",
        "etc/skel",
        "root",
        "home",
        "tmp",
        "var",
        "var/tmp",
        "var/log",
        "run",
        "proc",
        "sys",
        "dev",
        "usr/bin",
        "usr/lib",
        "usr/share",
        "opt",
        "srv",
        "mnt",
        "media",
    ] {
        fs::create_dir_all(root.join(dir))?;
    }
    set_mode(&root.join("tmp"), 0o1777)?;
    set_mode(&root.join("var/tmp"), 0o1777)?;
    set_mode(&root.join("root"), 0o700)?;

    let shell = spec
        .base
        .shell
        .clone()
        .unwrap_or_else(|| "/bin/sh".to_string());

    let mut os_release = format!(
        "NAME=\"{}\"\nPRETTY_NAME=\"{}\"\nID={}\nID_LIKE=\"linux\"\nVERSION_ID=\"{}\"\nVERSION=\"{}\"\nVERSION_CODENAME=\"{}\"\nHOME_URL=\"{}\"\nBUILD_ID=\"cit-mk\"\n",
        escape(spec.image.effective_name()),
        escape(&spec.image.pretty_version()),
        spec.image.id,
        escape(&spec.image.version),
        escape(&spec.image.version),
        escape(&spec.image.id),
        escape(spec.image.homepage.as_deref().unwrap_or("")),
    );
    if let Some(logo) = spec.image.logo.as_deref().filter(|l| !l.trim().is_empty()) {
        os_release.push_str(&format!("LOGO=\"{}\"\n", escape(logo)));
    }
    write_file(root, "etc/os-release", &os_release, 0o644)?;
    write_file(root, "usr/lib/os-release", &os_release, 0o644)?;

    write_file(
        root,
        "etc/hostname",
        &format!("{}\n", spec.image.hostname()),
        0o644,
    )?;
    write_file(
        root,
        "etc/hosts",
        &format!(
            "127.0.0.1\tlocalhost\n::1\t\tlocalhost\n127.0.1.1\t{}\n",
            spec.image.hostname()
        ),
        0o644,
    )?;

    let machine_id = match &spec.image.machine_id {
        Some(id) => id.clone(),
        None => generate_machine_id(&spec.image.id, &spec.image.version),
    };
    write_file(root, "etc/machine-id", &format!("{}\n", machine_id), 0o444)?;

    write_file(
        root,
        "etc/fstab",
        "proc\t/proc\tproc\tdefaults\t0\t0\n\
         sysfs\t/sys\tsysfs\tdefaults\t0\t0\n\
         devtmpfs\t/dev\tdevtmpfs\tmode=0755,nosuid\t0\t0\n\
         tmpfs\t/tmp\ttmpfs\tmode=1777,nosuid,nodev\t0\t0\n",
        0o644,
    )?;

    let language = spec
        .locale
        .language
        .clone()
        .unwrap_or_else(|| "C.UTF-8".to_string());
    write_file(
        root,
        "etc/locale.conf",
        &format!("LANG={}\n", language),
        0o644,
    )?;
    if let Some(keymap) = &spec.locale.keymap {
        write_file(
            root,
            "etc/vconsole.conf",
            &format!("KEYMAP={}\n", keymap),
            0o644,
        )?;
    }
    if let Some(timezone) = &spec.locale.timezone {
        write_file(root, "etc/timezone", &format!("{}\n", timezone), 0o644)?;
        let zone = root.join("usr/share/zoneinfo").join(timezone);
        if zone.exists() {
            let localtime = root.join("etc/localtime");
            remove_existing(&localtime)?;
            symlink(Path::new("/usr/share/zoneinfo").join(timezone), &localtime)?;
        }
    }

    write_users(spec, root, &shell)?;
    // Match the installed-system policy from citstrap: members of wheel
    // (including the default user) may use sudo when sudo is installed.
    if root.join("etc/sudoers").exists() {
        write_file(
            root,
            "etc/sudoers.d/10-wheel",
            "%wheel ALL=(ALL:ALL) ALL\n",
            0o440,
        )?;
    }
    write_cit_config(spec, root)?;
    write_services(spec, root)?;
    write_base_conf(spec, root)?;

    // Some `base` packages ship `/usr/bin/init -> openrc-init`. Point that
    // alias at the init the image actually boots when it is available, so
    // `/sbin/init` and `/usr/bin/init` resolve to the right program.
    let command = init_command(spec);
    if let Some(binary) = Path::new(&command).file_name() {
        let binary = binary.to_string_lossy();
        if binary != "init" {
            let target = root.join("usr/bin").join(binary.as_ref());
            let alias = root.join("usr/bin/init");
            if target.is_file() {
                remove_existing(&alias)?;
                symlink(Path::new(binary.as_ref()), &alias)?;
            }
        }
    }

    populate_ca_bundle(root)?;

    Ok(())
}

/// Generate the consolidated CA bundle that `update-ca-trust` would normally
/// write from a package post-install hook.
///
/// Image composition deliberately does not run package hooks, so reuse the
/// build host's extracted bundle when the image ships the `ca-certificates`
/// symlinks. Without it, every HTTPS client in the image has an empty trust
/// store.
fn populate_ca_bundle(root: &Path) -> Result<()> {
    let host_bundle = fs::read("/etc/ca-certificates/extracted/tls-ca-bundle.pem")
        .or_else(|_| fs::read("/etc/ssl/certs/ca-certificates.crt"));
    let Ok(bundle) = host_bundle else {
        return Ok(());
    };
    let mut destinations = Vec::new();
    let arch_dest = root.join("etc/ca-certificates/extracted/tls-ca-bundle.pem");
    if fs::symlink_metadata(root.join("etc/ssl/certs/ca-certificates.crt")).is_ok()
        && fs::symlink_metadata(&arch_dest).is_ok()
        && fs::metadata(&arch_dest)
            .map(|m| m.len() == 0)
            .unwrap_or(true)
    {
        destinations.push(arch_dest);
    }
    // Debian/Devuan ships ca-certificates.crt as a symlink to the Mozilla
    // bundle, and Alpine expects /etc/ssl/cert.pem. Both are real files once
    // their packages are extracted, but the bundle itself is built by a
    // post-install hook that image composition never runs.
    // Arch/Artix and Alpine ship these as symlinks to the extracted bundle.
    // Resolve the link inside the staged root so the target is written even
    // when the symlink itself has not been created yet.
    for rel in ["etc/ssl/certs/ca-certificates.crt", "etc/ssl/cert.pem"] {
        let path = root.join(rel);
        let target = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&path).unwrap_or_default();
                let resolved = if link.is_absolute() {
                    root.join(link.strip_prefix("/").unwrap_or(&link))
                } else {
                    path.parent().unwrap_or(root).join(&link)
                };
                normalize(&resolved).unwrap_or(resolved)
            }
            Ok(meta) if meta.file_type().is_file() && meta.len() == 0 => path.clone(),
            _ => continue,
        };
        destinations.push(target);
    }
    for destination in destinations {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        // Packages may ship the certificate file read-only; replace it rather
        // than opening it for truncation.
        remove_existing(&destination)?;
        fs::write(&destination, &bundle)?;
        set_mode(&destination, 0o444)?;
    }
    Ok(())
}

/// Services to enable: explicit entries plus the configured network manager.
fn write_services(spec: &ImageSpec, root: &Path) -> Result<()> {
    let mut services: Vec<String> = spec.services.enable.clone();
    if let Some(manager) = &spec.network.manager {
        if !services.iter().any(|service| service == manager) {
            services.push(manager.clone());
        }
    }
    if services.is_empty() {
        return Ok(());
    }

    write_file(
        root,
        "etc/cit-mk/services",
        &format!("{}\n", services.join("\n")),
        0o644,
    )?;

    let init = spec.base.init.as_deref().unwrap_or("systemd");
    if matches!(init, "openrc" | "sysvinit" | "sysv" | "sysv-rc") {
        // OpenRC and SysV-style init read /etc/runlevels or /etc/rcN.d.
        let runlevels = root.join("etc/runlevels/default");
        for service in &services {
            let script = root.join("etc/init.d").join(service);
            if !script.is_file() {
                // OpenRC services can also live in /etc/init.d without the
                // default runlevel; skip ones the package did not ship.
                continue;
            }
            fs::create_dir_all(&runlevels)?;
            let link = runlevels.join(service);
            if fs::symlink_metadata(&link).is_err() {
                symlink(Path::new("/etc/init.d").join(service), &link)?;
            }
        }
        return Ok(());
    }
    if init == "systemd" {
        let wants = root.join("etc/systemd/system/multi-user.target.wants");
        for service in &services {
            let name = if service.ends_with(".service")
                || service.ends_with(".target")
                || service.ends_with(".socket")
                || service.ends_with(".timer")
                || service.ends_with(".path")
            {
                service.clone()
            } else {
                format!("{}.service", service)
            };
            // `getty@tty1` and `serial-getty@ttyS0` are instances of a
            // template unit; link the instance name to the template file.
            let template = name
                .strip_suffix(".service")
                .and_then(|stem| {
                    stem.split_once('@')
                        .map(|(prefix, _)| format!("{prefix}@.service"))
                })
                .unwrap_or_else(|| name.clone());
            let candidates = [
                root.join("etc/systemd/system").join(&name),
                root.join("usr/lib/systemd/system").join(&name),
                root.join("etc/systemd/system").join(&template),
                root.join("usr/lib/systemd/system").join(&template),
            ];
            let Some(source) = candidates.into_iter().find(|path| path.is_file()) else {
                continue;
            };
            fs::create_dir_all(&wants)?;
            let link = wants.join(&name);
            if fs::symlink_metadata(&link).is_err() {
                let target = source
                    .strip_prefix(root)
                    .map(|path| Path::new("/").join(path))
                    .unwrap_or(source);
                symlink(&target, &link)?;
            }
        }
        return Ok(());
    }

    // runit enables a service by symlinking it into the default runlevel.
    // Numbered/serial gettys are named aliases of a generic service: the
    // service script derives the tty from the symlink name.
    let runsvdir = root.join("etc/runit/runsvdir/default");
    if !root.join("etc/runit/sv").is_dir() {
        // Not a runit image; the service list is still recorded in
        // /etc/cit-mk/services for the target installer.
        return Ok(());
    }
    for service in &services {
        let direct = root.join("etc/runit/sv").join(service);
        let source = if direct.is_dir() {
            direct
        } else if service.starts_with("agetty-") {
            let generic = root.join("etc/runit/sv/agetty-generic");
            if generic.is_dir() {
                generic
            } else {
                continue;
            }
        } else {
            continue;
        };
        fs::create_dir_all(&runsvdir)?;
        let link = runsvdir.join(service);
        remove_existing(&link)?;
        let target = source
            .strip_prefix(root)
            .map(|path| Path::new("/").join(path))
            .unwrap_or(source);
        symlink(&target, &link)?;
    }
    Ok(())
}

/// Copy image-owned files declared under `[files]` into the staged root.
///
/// Sources are resolved relative to the spec file so a spec and its branding
/// assets can live together in a repository.
fn apply_files(spec: &ImageSpec, base: &Path, root: &Path) -> Result<()> {
    for (destination, source) in &spec.files {
        let expanded = expand_path(source);
        let source = if expanded.is_absolute() {
            expanded
        } else {
            base.join(expanded)
        };
        if !source.is_file() {
            bail!(
                "[files] source for '{}' not found: {}",
                destination,
                source.display()
            );
        }
        let rel = Path::new(destination)
            .strip_prefix("/")
            .with_context(|| format!("invalid [files] destination '{}'", destination))?;
        let dest = safe_join(root, rel)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        remove_existing(&dest)?;
        fs::copy(&source, &dest)
            .with_context(|| format!("copy {} to {}", source.display(), destination))?;
    }
    Ok(())
}

fn write_base_conf(spec: &ImageSpec, root: &Path) -> Result<()> {
    let mut content = String::new();
    if let Some(libc) = &spec.base.libc {
        content.push_str(&format!("LIBC={}\n", libc));
    }
    if let Some(init) = &spec.base.init {
        content.push_str(&format!("INIT={}\n", init));
    }
    if let Some(manager) = &spec.network.manager {
        content.push_str(&format!("NETWORK_MANAGER={}\n", manager));
    }
    if content.is_empty() {
        return Ok(());
    }
    write_file(root, "etc/cit-mk/base.conf", &content, 0o644)
}

fn init_command(spec: &ImageSpec) -> String {
    if let Some(command) = spec.init.as_ref().and_then(|init| init.command.clone()) {
        return command;
    }
    if let Some(init) = &spec.base.init {
        return match init.as_str() {
            // Artix ships the init binary as `runit-init`; `runit` is the
            // supervision tool.
            "runit" => "/sbin/runit-init".to_string(),
            "openrc" => "/sbin/openrc-init".to_string(),
            "systemd" | "sysvinit" | "sysv" | "sysv-rc" => "/sbin/init".to_string(),
            other => format!("/sbin/{}", other),
        };
    }
    "/sbin/init".to_string()
}

/// Hash a plaintext password with the host's `openssl passwd -6` (SHA-512
/// crypt). Values that already look like a crypt hash are passed through, so
/// `password_hash` keeps working unchanged.
fn hash_password(value: &str) -> Result<String> {
    if value.starts_with('$') && value.matches('$').count() >= 2 {
        return Ok(value.to_string());
    }
    let output = Command::new("openssl")
        .args(["passwd", "-6", value])
        .output()
        .context("run `openssl passwd -6` (is openssl installed?)")?;
    if !output.status.success() {
        bail!(
            "`openssl passwd -6` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let hash = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !hash.starts_with("$6$") {
        bail!("openssl did not return a SHA-512 crypt hash: {}", hash);
    }
    Ok(hash)
}

fn write_users(spec: &ImageSpec, root: &Path, shell: &str) -> Result<()> {
    use std::collections::BTreeMap;

    let users: &UsersSection = &spec.users;
    let mut passwd = String::from("root:x:0:0:root:/root:/bin/sh\n");
    let root_password = match (
        users.root_password.as_deref(),
        users.root_password_hash.as_deref(),
    ) {
        (Some(plain), _) => hash_password(plain)?,
        (None, Some(hash)) => hash.to_string(),
        (None, None) => "!".to_string(),
    };
    let mut shadow = format!("root:{}::0:::::\n", root_password);

    // name -> (gid, members)
    let mut groups: BTreeMap<String, (u32, Vec<String>)> = BTreeMap::new();
    groups.insert("root".to_string(), (0, Vec::new()));
    for (name, gid) in [
        ("wheel", 10),
        ("audio", 63),
        ("video", 64),
        ("network", 90),
        ("users", 100),
    ] {
        groups.insert(name.to_string(), (gid, Vec::new()));
    }

    if let Some(user) = &users.default_user {
        let uid = users.uid();
        let gid = uid;
        let home = users.home().unwrap_or_else(|| format!("/home/{}", user));
        let user_shell = users.shell(shell);
        passwd.push_str(&format!(
            "{}:x:{}:{}:{}:{}:{}\n",
            user, uid, gid, user, home, user_shell
        ));
        let user_password = match (users.password.as_deref(), users.password_hash.as_deref()) {
            (Some(plain), _) => hash_password(plain)?,
            (None, Some(hash)) => hash.to_string(),
            (None, None) => "!".to_string(),
        };
        shadow.push_str(&format!("{}:{}::0:99999:7:::\n", user, user_password));
        groups.insert(user.clone(), (gid, Vec::new()));
        for extra in &users.groups {
            if !groups.contains_key(extra) {
                let next = 2000 + groups.len() as u32;
                groups.insert(extra.clone(), (next, Vec::new()));
            }
            if let Some(group) = groups.get_mut(extra) {
                group.1.push(user.clone());
            }
        }

        let home_path = root.join(home.trim_start_matches('/'));
        fs::create_dir_all(&home_path)?;
        set_mode(&home_path, 0o755)?;
        write_file(root, "etc/skel/.profile", &default_profile(), 0o644)?;
        write_file(root, "etc/skel/.bashrc", &default_profile(), 0o644)?;
        fs::copy(root.join("etc/skel/.profile"), home_path.join(".profile"))?;
        fs::copy(root.join("etc/skel/.bashrc"), home_path.join(".bashrc"))?;
    }

    let mut group = String::new();
    for (name, (gid, members)) in &groups {
        group.push_str(&format!("{}:x:{}:{}\n", name, gid, members.join(",")));
    }

    // Keep accounts shipped by the distribution (daemon, system users, …)
    // but always replace entries this image manages, so a package-provided
    // locked `root:!` line cannot shadow the configured password.
    let passwd_path = root.join("etc/passwd");
    if passwd_path.is_file() {
        let existing = fs::read_to_string(&passwd_path).unwrap_or_default();
        passwd = merge_accounts(&existing, &passwd);
    }
    let group_path = root.join("etc/group");
    if group_path.is_file() {
        let existing = fs::read_to_string(&group_path).unwrap_or_default();
        group = merge_accounts(&existing, &group);
    }
    let shadow_path = root.join("etc/shadow");
    if shadow_path.is_file() {
        let existing = fs::read_to_string(&shadow_path).unwrap_or_default();
        shadow = merge_accounts(&existing, &shadow);
    }
    write_file(root, "etc/passwd", &passwd, 0o644)?;
    write_file(root, "etc/shadow", &shadow, 0o600)?;
    write_file(root, "etc/group", &group, 0o644)?;
    Ok(())
}

/// Merge package-provided account databases with the entries generated for
/// this image. Generated entries win for the names they define.
fn merge_accounts(existing: &str, generated: &str) -> String {
    use std::collections::HashSet;
    let managed: HashSet<&str> = generated
        .lines()
        .filter_map(|line| line.split(':').next())
        .filter(|name| !name.is_empty())
        .collect();
    let mut merged = String::new();
    for line in generated.lines().chain(
        existing
            .lines()
            .filter(|line| !managed.contains(line.split(':').next().unwrap_or(""))),
    ) {
        merged.push_str(line);
        merged.push('\n');
    }
    merged
}

fn default_profile() -> String {
    "# Generated by cit-mk iso\n\
     export PATH=\"/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin\"\n\
     export LANG=\"${LANG:-C.UTF-8}\"\n"
        .to_string()
}

fn write_cit_config(spec: &ImageSpec, root: &Path) -> Result<()> {
    let mut config = String::from(
        "# Generated by cit-mk iso.\n\
         # Edit these repositories if the build-time paths are not available at runtime.\n",
    );
    if spec.image.include_repo {
        config.push_str("\n[citadel/core]\nurl = /citadel/core\ntype = citpkg\nenabled = 1\n");
    } else {
        for (name, repo) in &spec.repos {
            if !repo.enabled {
                continue;
            }
            let mut section = format!("\n[{}]\nurl = {}\n", name, repo.url);
            if repo.kind == "source" {
                let source_type = repo.source.as_deref().unwrap_or("aur");
                section.push_str(&format!("type = {}\n", source_type));
                if source_type == "gentoo" && repo.url.trim().is_empty() {
                    section = format!("\n[{}]\ntype = gentoo\n", name);
                }
            } else {
                section.push_str(&format!("type = {}\n", repo.kind));
            }
            if let Some(suite) = &repo.suite {
                section.push_str(&format!("suite = {}\n", suite));
            }
            if let Some(distro) = &repo.distro {
                section.push_str(&format!("distro = {}\n", distro));
            }
            if let Some(version) = &repo.version {
                section.push_str(&format!("version = {}\n", version));
            }
            section.push_str("enabled = 1\n");
            config.push_str(&section);
        }
    }
    write_file(root, "etc/cit.conf", &config, 0o644)?;
    write_file(root, "root/.cit.conf", &config, 0o600)?;
    if let Some(user) = &spec.users.default_user {
        let path = format!("home/{}/.cit.conf", user);
        write_file(root, &path, &config, 0o600)?;
    }
    Ok(())
}

fn include_repo(
    spec: &ImageSpec,
    catalog: &Catalog,
    selected: &BTreeMap<String, Candidate>,
    root: &Path,
) -> Result<()> {
    if !spec.image.include_repo {
        return Ok(());
    }
    let dest = root.join("citadel/core");
    fs::create_dir_all(&dest)?;
    let mut index = Index {
        repo: RepoMeta {
            name: "citadel/core".to_string(),
            arch: spec.image.arch.clone(),
            updated: now_ts(),
        },
        packages: BTreeMap::new(),
    };
    for candidate in selected.values() {
        let repo = &catalog.repos[candidate.repo_idx];
        let dir = match &repo.source {
            RepoSource::Local(dir) => dir,
            RepoSource::Remote { .. } | RepoSource::Source => bail!(
                "cannot include repository '{}' in the image: only local citpkg \
                 repositories can be embedded",
                repo.name
            ),
        };
        let source = dir.join(&candidate.pkg.filename);
        if source.is_file() {
            fs::copy(&source, dest.join(&candidate.pkg.filename))?;
        }
        index
            .packages
            .insert(candidate.name.clone(), IndexPackage::from(&candidate.pkg));
    }
    let content = toml::to_string_pretty(&index)?;
    write_file(root, "citadel/core/index.toml", &content, 0o644)?;
    Ok(())
}

fn write_file(root: &Path, rel: &str, content: &str, mode: u32) -> Result<()> {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, content)?;
    set_mode(&path, mode)?;
    Ok(())
}

fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn generate_machine_id(id: &str, version: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(id.as_bytes());
    hasher.update(version.as_bytes());
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        let mut buf = [0u8; 32];
        if file.read_exact(&mut buf).is_ok() {
            hasher.update(buf);
        }
    }
    let digest = hasher.finalize();
    digest[..16]
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .collect()
}

// ═══════════════════════════════════════════════════════════════════════════
// Verification
// ═══════════════════════════════════════════════════════════════════════════

/// True when a normalized path lies under a directory that is mounted at boot.
fn hidden_runtime_path(root: &Path, resolved: &Path) -> Option<bool> {
    let rel = resolved.strip_prefix(root).ok()?;
    let first = rel.components().next()?;
    let Component::Normal(first) = first else {
        return Some(false);
    };
    Some(matches!(first.to_str()?, "run" | "proc" | "sys" | "dev"))
}

fn verify_stage(spec: &ImageSpec, root: &Path) -> Result<()> {
    let mut problems = Vec::new();

    for required in &spec.verify.required {
        let rel = required.trim_start_matches('/');
        if !root.join(rel).exists() {
            problems.push(format!("required path is missing: {}", required));
        }
    }

    if !spec.verify.allow_broken_symlinks {
        for entry in walkdir::WalkDir::new(root).follow_links(false) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            if !entry.file_type().is_symlink() {
                continue;
            }
            let path = entry.path();
            let target = match fs::read_link(path) {
                Ok(target) => target,
                Err(_) => continue,
            };
            let rel = match path.strip_prefix(root) {
                Ok(rel) => rel,
                Err(_) => continue,
            };
            let resolved = if target.is_absolute() {
                root.join(target.strip_prefix("/").unwrap_or(&target))
            } else {
                match path.parent() {
                    Some(parent) => parent.join(&target),
                    None => root.join(&target),
                }
            };
            // `/run`, `/proc`, `/sys` and `/dev` are mounted at boot, so links
            // such as `/var/lock -> ../run/lock` and the supervisor links under
            // `/etc/runit/sv` are expected to dangle in the staged tree.
            let runtime = normalize(&resolved)
                .and_then(|path| hidden_runtime_path(root, &path))
                .unwrap_or(false);
            if !runtime && !resolved.exists() {
                problems.push(format!(
                    "broken symlink: /{} -> {}",
                    rel.display(),
                    target.display()
                ));
            }
        }
    }

    if problems.is_empty() {
        return Ok(());
    }
    bail!("image verification failed:\n  {}", problems.join("\n  "))
}

// ═══════════════════════════════════════════════════════════════════════════
// Output: rootfs and ISO
// ═══════════════════════════════════════════════════════════════════════════

fn finish_rootfs(output: &Path, stage: &Path, force: bool) -> Result<()> {
    if output.exists() {
        if !force {
            bail!(
                "output {} already exists; pass --force to replace it",
                output.display()
            );
        }
        if output.is_dir() {
            fs::remove_dir_all(output)?;
        } else {
            fs::remove_file(output)?;
        }
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    move_tree(stage, output)
}

/// Build modules.dep and its binary indexes in the staged root so the running
/// live system (not just the initramfs) can autoload drivers through udev.
fn index_stage_modules(stage: &Path) -> Result<()> {
    let modules_base = [stage.join("usr/lib/modules"), stage.join("lib/modules")]
        .into_iter()
        .find(|path| path.is_dir())
        .ok_or_else(|| anyhow!("staged root has no kernel modules directory"))?;
    let mut versions: Vec<String> = fs::read_dir(&modules_base)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().join("kernel").is_dir())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    versions.sort();
    let version = versions.pop().ok_or_else(|| {
        anyhow!(
            "no kernel module tree found under {}",
            modules_base.display()
        )
    })?;
    let output = Command::new("depmod")
        .arg("-b")
        .arg(stage)
        .arg("-a")
        .arg(&version)
        .output()
        .context("run depmod on staged root")?;
    if !output.status.success() {
        bail!(
            "depmod failed for staged modules {}:\n{}",
            version,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn finish_iso(spec: &ImageSpec, stage: &Path, output: &Path, force: bool) -> Result<()> {
    let work = TempDir::new()?;
    let kernel = locate_kernel(spec, stage)?;
    ensure_init(spec, stage)?;
    index_stage_modules(stage)?;

    let iso_dir = work.path().join("iso");
    fs::create_dir_all(iso_dir.join("boot/grub"))?;
    fs::copy(&kernel, iso_dir.join("boot/vmlinuz"))
        .with_context(|| format!("copy kernel {}", kernel.display()))?;

    // The live root is a compressed read-only SquashFS image. The initramfs
    // only carries busybox/kmod/util-linux, the storage modules and an init
    // script that mounts the image through an overlay. This keeps the ISO
    // bootable with far less RAM than packing the whole root into initramfs.
    let squashfs = work.path().join("rootfs.squashfs");
    println!("{} Building SquashFS live root...", "::".bold());
    build_squashfs(stage, &squashfs)?;
    fs::copy(&squashfs, iso_dir.join("boot/rootfs.squashfs"))
        .context("copy rootfs.squashfs into ISO")?;

    let initramfs_root = work.path().join("initramfs");
    build_live_initramfs(spec, stage, &initramfs_root)?;
    let initrd = work.path().join("initrd.img");
    pack_initramfs(&initramfs_root, &initrd)?;
    fs::copy(&initrd, iso_dir.join("boot/initrd.img"))?;
    write_grub_config(spec, &iso_dir.join("boot/grub/grub.cfg"), stage)?;

    let temp_iso = work.path().join("image.iso");
    let result = Command::new("grub-mkrescue")
        .arg("-o")
        .arg(&temp_iso)
        .arg(&iso_dir)
        .output()
        .context("run grub-mkrescue")?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let hint = if stderr.contains("mformat") || stderr.contains("mtools") {
            "\n\nhint: grub-mkrescue needs mtools to build the EFI image; install the `mtools` package"
        } else {
            ""
        };
        bail!("grub-mkrescue failed:\n{}{}", stderr.trim(), hint);
    }

    if output.exists() {
        if !force {
            bail!(
                "output {} already exists; pass --force to replace it",
                output.display()
            );
        }
        if output.is_dir() {
            fs::remove_dir_all(output)?;
        } else {
            fs::remove_file(output)?;
        }
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    move_tree(&temp_iso, output)
}

fn command_available(tool: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {tool} >/dev/null 2>&1"))
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn copy_with_mode(source: &Path, dest: &Path, mode: u32) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, dest)
        .with_context(|| format!("copy {} to {}", source.display(), dest.display()))?;
    set_mode(dest, mode)?;
    Ok(())
}

fn squashfs_tool(stage: &Path) -> Result<(PathBuf, Option<String>)> {
    if command_available("mksquashfs") {
        return Ok((PathBuf::from("mksquashfs"), None));
    }
    for relative in [
        "usr/bin/mksquashfs",
        "bin/mksquashfs",
        "usr/sbin/mksquashfs",
        "sbin/mksquashfs",
    ] {
        let candidate = stage.join(relative);
        if candidate.is_file() {
            let paths = [stage.join("usr/lib"), stage.join("lib")];
            let ld_path = std::env::join_paths(paths)
                .map(|joined| joined.to_string_lossy().to_string())
                .unwrap_or_default();
            return Ok((candidate, Some(ld_path)));
        }
    }
    bail!(
        "mksquashfs not found on the build host or in the staged root; \
         install squashfs-tools on the host or add it to [packages]"
    )
}

fn build_squashfs(stage: &Path, output: &Path) -> Result<()> {
    let (tool, ld_path) = squashfs_tool(stage)?;
    let mut command = Command::new(&tool);
    command
        .arg(stage)
        .arg(output)
        .args(["-noappend", "-all-root", "-comp", "gzip"]);
    if let Some(ld_path) = ld_path {
        command.env("LD_LIBRARY_PATH", ld_path);
    }
    let result = command.output().context("run mksquashfs")?;
    if !result.status.success() {
        bail!(
            "mksquashfs failed:\n{}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    if !output.is_file() {
        bail!("SquashFS image was not created at {}", output.display());
    }
    Ok(())
}

fn elf_needed(binary: &Path) -> Result<Vec<String>> {
    let output = Command::new("readelf")
        .arg("-d")
        .arg(binary)
        .output()
        .with_context(|| format!("run readelf on {}", binary.display()))?;
    if !output.status.success() {
        bail!("readelf -d {} failed", binary.display());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut needed = Vec::new();
    for line in text.lines() {
        if !line.contains("(NEEDED)") {
            continue;
        }
        let Some(start) = line.find('[') else {
            continue;
        };
        let rest = &line[start + 1..];
        let Some(end) = rest.find(']') else {
            continue;
        };
        needed.push(rest[..end].to_string());
    }
    Ok(needed)
}

fn elf_interpreter(binary: &Path) -> Result<Option<String>> {
    let output = Command::new("readelf")
        .arg("-l")
        .arg(binary)
        .output()
        .with_context(|| format!("run readelf on {}", binary.display()))?;
    if !output.status.success() {
        bail!("readelf -l {} failed", binary.display());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let Some(pos) = line.find("Requesting program interpreter:") else {
            continue;
        };
        let rest = line[pos + "Requesting program interpreter:".len()..].trim();
        let value = rest.split(']').next().unwrap_or(rest).trim();
        if !value.is_empty() {
            return Ok(Some(value.to_string()));
        }
    }
    Ok(None)
}

fn stage_library(stage: &Path, soname: &str) -> Option<PathBuf> {
    ["usr/lib", "lib", "usr/lib64", "lib64"]
        .into_iter()
        .map(|dir| stage.join(dir).join(soname))
        .find(|path| path.exists())
}

fn install_elf_deps(
    stage: &Path,
    root: &Path,
    binary: &Path,
    seen: &mut BTreeSet<String>,
) -> Result<()> {
    for soname in elf_needed(binary)? {
        if !seen.insert(soname.clone()) {
            continue;
        }
        let source = stage_library(stage, &soname).ok_or_else(|| {
            anyhow!(
                "staged root is missing shared library '{}' required by {}",
                soname,
                binary.display()
            )
        })?;
        let dest = root.join("usr/lib").join(&soname);
        copy_with_mode(&source, &dest, 0o755)?;
        install_elf_deps(stage, root, &source, seen)?;
    }
    if let Some(interpreter) = elf_interpreter(binary)? {
        let basename = Path::new(&interpreter)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("ld-linux-x86-64.so.2");
        let dest = root.join("usr/lib").join(basename);
        if !dest.exists() {
            let source = [
                stage.join(interpreter.trim_start_matches('/')),
                stage.join("usr/lib").join(basename),
                stage.join("lib").join(basename),
            ]
            .into_iter()
            .find(|path| path.exists())
            .ok_or_else(|| {
                anyhow!(
                    "staged root is missing ELF interpreter '{}' required by {}",
                    interpreter,
                    binary.display()
                )
            })?;
            copy_with_mode(&source, &dest, 0o755)?;
        }
    }
    Ok(())
}

fn staged_file(stage: &Path, candidates: &[&str], what: &str) -> Result<PathBuf> {
    candidates
        .iter()
        .map(|relative| stage.join(relative))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            anyhow!(
                "staged root has no {what} (looked for: {}); add the providing package to [packages]",
                candidates.join(", ")
            )
        })
}

fn module_stem(path: &str) -> String {
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    let stem = name
        .strip_suffix(".ko.zst")
        .or_else(|| name.strip_suffix(".ko.xz"))
        .or_else(|| name.strip_suffix(".ko.gz"))
        .or_else(|| name.strip_suffix(".ko"))
        .unwrap_or(name);
    stem.replace('-', "_")
}

fn build_live_initramfs(spec: &ImageSpec, stage: &Path, root: &Path) -> Result<()> {
    for dir in ["usr/bin", "usr/lib", "etc", "proc", "sys", "dev", "run"] {
        fs::create_dir_all(root.join(dir))?;
    }
    for (name, target) in [
        ("bin", "usr/bin"),
        ("sbin", "usr/bin"),
        ("lib", "usr/lib"),
        ("lib64", "usr/lib"),
        ("usr/lib64", "lib"),
    ] {
        symlink(target, root.join(name))
            .with_context(|| format!("create initramfs link {name}"))?;
    }
    symlink("/proc/self/mounts", root.join("etc/mtab"))?;

    let busybox = staged_file(
        stage,
        &["usr/lib/initcpio/busybox", "usr/bin/busybox", "bin/busybox"],
        "busybox binary (mkinitcpio-busybox or busybox)",
    )?;
    let kmod = staged_file(
        stage,
        &["usr/bin/kmod", "bin/kmod", "usr/sbin/kmod"],
        "kmod binary",
    )?;
    let mount = staged_file(
        stage,
        &["usr/bin/mount", "bin/mount", "usr/sbin/mount"],
        "util-linux mount binary",
    )?;
    let switch_root = staged_file(
        stage,
        &[
            "usr/bin/switch_root",
            "bin/switch_root",
            "usr/sbin/switch_root",
        ],
        "util-linux switch_root binary",
    )?;

    let mut seen = BTreeSet::new();
    for (name, source) in [
        ("busybox", &busybox),
        ("kmod", &kmod),
        ("mount", &mount),
        ("switch_root", &switch_root),
    ] {
        let dest = root.join("usr/bin").join(name);
        copy_with_mode(source, &dest, 0o755)?;
        install_elf_deps(stage, root, &dest, &mut seen)?;
    }
    for (link, target) in [
        ("modprobe", "kmod"),
        ("insmod", "kmod"),
        ("rmmod", "kmod"),
        ("lsmod", "kmod"),
        ("sh", "busybox"),
    ] {
        symlink(target, root.join("usr/bin").join(link))?;
    }

    // Copy only the kernel modules needed to find the live medium and mount
    // the SquashFS + overlay root, plus their depmod dependency closure.
    let modules_base = [stage.join("usr/lib/modules"), stage.join("lib/modules")]
        .into_iter()
        .find(|path| path.is_dir())
        .ok_or_else(|| anyhow!("staged root has no kernel modules directory"))?;
    let mut versions: Vec<String> = fs::read_dir(&modules_base)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().join("kernel").is_dir())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    versions.sort();
    let version = versions.pop().ok_or_else(|| {
        anyhow!(
            "no kernel module tree found under {}",
            modules_base.display()
        )
    })?;

    let dep_output = Command::new("depmod")
        .args(["-n", "-b"])
        .arg(stage)
        .arg(&version)
        .output()
        .context("run depmod for live initramfs")?;
    let mut dep_text = String::from_utf8_lossy(&dep_output.stdout).to_string();
    if dep_text.trim().is_empty() {
        let retry = Command::new("depmod")
            .args(["-n", "-b"])
            .arg(stage)
            .args(["-m", "/usr/lib/modules", &version])
            .output()
            .context("run depmod for live initramfs (merged /usr)")?;
        if !retry.status.success() || retry.stdout.is_empty() {
            bail!(
                "depmod could not index staged modules for {}:\n{}",
                version,
                String::from_utf8_lossy(&dep_output.stderr).trim()
            );
        }
        dep_text = String::from_utf8_lossy(&retry.stdout).to_string();
    }

    let mut modules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut raw_lines: BTreeMap<String, String> = BTreeMap::new();
    for line in dep_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let (module, rest) = line.split_once(':').unwrap_or((line, ""));
        let module = module.trim().to_string();
        if module.is_empty() {
            continue;
        }
        let deps: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
        if !raw_lines.contains_key(&module) {
            order.push(module.clone());
        }
        raw_lines.insert(module.clone(), line.to_string());
        modules.insert(module, deps);
    }

    const WANTED_MODULES: &[&str] = &[
        "isofs",
        "squashfs",
        "overlay",
        "loop",
        "dm_mod",
        "cdrom",
        "sr_mod",
        "scsi_mod",
        "sd_mod",
        "ahci",
        "libahci",
        "ata_piix",
        "libata",
        "pata_acpi",
        "virtio",
        "virtio_ring",
        "virtio_pci",
        "virtio_blk",
        "virtio_scsi",
        "virtio_net",
        "e1000",
        "e1000e",
        "usbcore",
        "usb_common",
        "xhci_hcd",
        "xhci_pci",
        "ehci_pci",
        "ohci_pci",
        "usb_storage",
        "uas",
        "vfat",
        "fat",
        "nls_cp437",
        "nls_iso8859_1",
        "nls_utf8",
    ];
    let mut wanted: BTreeSet<String> = BTreeSet::new();
    let mut queue: Vec<String> = Vec::new();
    for module in modules.keys() {
        let stem = module_stem(module);
        if WANTED_MODULES.iter().any(|name| *name == stem) && wanted.insert(module.clone()) {
            queue.push(module.clone());
        }
    }
    while let Some(module) = queue.pop() {
        if let Some(deps) = modules.get(&module) {
            for dep in deps {
                if wanted.insert(dep.clone()) {
                    queue.push(dep.clone());
                }
            }
        }
    }

    let dest_modules = root.join("usr/lib/modules").join(&version);
    fs::create_dir_all(&dest_modules)?;
    let mut dep_file = String::new();
    for module in &order {
        if !wanted.contains(module) {
            continue;
        }
        let source = modules_base.join(&version).join(module);
        let dest = dest_modules.join(module);
        copy_with_mode(&source, &dest, 0o644)?;
        if let Some(line) = raw_lines.get(module) {
            dep_file.push_str(line);
            dep_file.push('\n');
        }
    }
    fs::write(dest_modules.join("modules.dep"), dep_file)?;

    // libkmod's modprobe only reads the binary indexes; generate them from the
    // filtered module tree we just copied.  Missing modules.order/modules.builtin
    // warnings are harmless.
    let depmod = Command::new("depmod")
        .arg("-b")
        .arg(root)
        .arg("-a")
        .arg(&version)
        .output()
        .context("run depmod on live initramfs")?;
    if !depmod.status.success() {
        bail!(
            "depmod failed for live initramfs {}:\n{}",
            version,
            String::from_utf8_lossy(&depmod.stderr).trim()
        );
    }

    let init = init_command(spec);
    let init_quoted = format!("'{}'", init.replace('\'', "'\\''"));
    let module_list = WANTED_MODULES.join(" ");
    let script = format!(
        "#!/bin/busybox sh\n\
         export PATH=/usr/bin:/usr/sbin\n\
         bb=/usr/bin/busybox\n\
         $bb mkdir -p /proc /sys /dev /run /newroot\n\
         /usr/bin/mount -t proc proc /proc\n\
         /usr/bin/mount -t sysfs sysfs /sys\n\
         /usr/bin/mount -t devtmpfs devtmpfs /dev\n\
         $bb mkdir -p /dev/pts /dev/shm\n\
         /usr/bin/mount -t devpts devpts /dev/pts\n\
         /usr/bin/mount -t tmpfs -o mode=0755 tmpfs /run\n\
         $bb mkdir -p /run/media /run/ro /run/overlay/upper /run/overlay/work /run/mount\n\
         for module in {module_list}; do\n\
             /usr/bin/modprobe \"$module\" >/dev/null 2>&1 || true\n\
         done\n\
         vtoy_dev=\"\"\n\
         if [ ! -b /dev/mapper/ventoy ] && [ ! -b /dev/dm-0 ] && [ -f /ventoy/ventoy_image_map ] && [ -f /ventoy/ventoy_os_param ] && [ -x /ventoy/tool/vtoydm ] && [ -x /ventoy/tool/vtoydump ] && [ -x /ventoy/tool/dmsetup ]; then\n\
             $bb mkdir -p /dev/mapper\n\
             [ -c /dev/mapper/control ] || $bb mknod /dev/mapper/control c 10 236\n\
             vtdisk=$(/ventoy/tool/vtoydump -f /ventoy/ventoy_os_param 2>/dev/null | $bb cut -d'#' -f1 | $bb head -n 1)\n\
             if [ -b \"$vtdisk\" ] && /ventoy/tool/vtoydm -p -f /ventoy/ventoy_image_map -d \"$vtdisk\" > /run/ventoy_dm_table 2>/dev/null; then\n\
                 if /ventoy/tool/dmsetup --readonly create ventoy /run/ventoy_dm_table >/dev/null 2>&1; then\n\
                     /ventoy/tool/dmsetup mknodes >/dev/null 2>&1 || true\n\
                     if [ -b /dev/mapper/ventoy ]; then\n\
                         vtoy_dev=/dev/mapper/ventoy\n\
                     elif [ -b /dev/dm-0 ]; then\n\
                         vtoy_dev=/dev/dm-0\n\
                     elif [ -r /sys/block/dm-0/dev ]; then\n\
                         dmdev=$($bb cat /sys/block/dm-0/dev)\n\
                         $bb mknod /dev/ventoy_dm b $(echo \"$dmdev\" | $bb cut -d: -f1) $(echo \"$dmdev\" | $bb cut -d: -f2) 2>/dev/null || true\n\
                         [ -b /dev/ventoy_dm ] && vtoy_dev=/dev/ventoy_dm\n\
                     fi\n\
                 fi\n\
             fi\n\
         fi\n\
         media=\"\"\n\
         tries=0\n\
         while [ -z \"$media\" ] && [ \"$tries\" -lt 30 ]; do\n\
             for dev in /dev/sr0 /dev/sr1 /dev/cdrom /dev/mapper/ventoy /dev/dm-0 $vtoy_dev; do\n\
                 [ -b \"$dev\" ] || continue\n\
                 if /usr/bin/mount -t iso9660 -o ro \"$dev\" /run/media 2>/dev/null; then\n\
                     if [ -f /run/media/boot/rootfs.squashfs ]; then\n\
                         media=\"$dev\"\n\
                         break\n\
                     fi\n\
                     /usr/bin/mount -o remount,ro /run/media >/dev/null 2>&1 || true\n\
                     $bb umount /run/media\n\
                 fi\n\
             done\n\
             [ -n \"$media\" ] && break\n\
             tries=$((tries + 1))\n\
             $bb sleep 1\n\
         done\n\
         if [ -z \"$media\" ]; then\n\
             echo 'citadelos: cannot find live medium containing /boot/rootfs.squashfs' >&2\n\
             exec $bb sh\n\
         fi\n\
         loopdev=$($bb losetup -f) || exec $bb sh\n\
         $bb losetup \"$loopdev\" /run/media/boot/rootfs.squashfs || exec $bb sh\n\
         /usr/bin/mount -t squashfs -o ro \"$loopdev\" /run/ro || exec $bb sh\n\
         /usr/bin/mount -t overlay overlay -o lowerdir=/run/ro,upperdir=/run/overlay/upper,workdir=/run/overlay/work /newroot || exec $bb sh\n\
         $bb mkdir -p /newroot/proc /newroot/sys /newroot/dev /newroot/run\n\
         /usr/bin/mount --move /run /newroot/run\n\
         /usr/bin/mount --move /proc /newroot/proc\n\
         /usr/bin/mount --move /sys /newroot/sys\n\
         /usr/bin/mount --move /dev /newroot/dev\n\
         exec /usr/bin/switch_root /newroot {init_quoted}\n"
    );
    write_file(root, "init", &script, 0o755)?;
    Ok(())
}

fn locate_kernel(spec: &ImageSpec, stage: &Path) -> Result<PathBuf> {
    if let Some(kernel) = &spec.kernel {
        if let Some(path) = &kernel.path {
            let path = expand_path(path);
            if !path.is_file() {
                bail!("kernel image not found: {}", path.display());
            }
            return Ok(path);
        }
    }
    for candidate in ["boot/vmlinuz", "boot/bzImage", "boot/Image", "boot/kernel"] {
        let path = stage.join(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    // Artix packages keep the kernel in the module tree and rely on the
    // package hook to copy it to /boot. Image composition does not run hooks.
    if let Ok(modules) = fs::read_dir(stage.join("usr/lib/modules")) {
        let mut kernels: Vec<PathBuf> = modules
            .flatten()
            .flat_map(|entry| {
                ["vmlinuz", "bzImage", "Image"]
                    .iter()
                    .map(move |name| entry.path().join(name))
            })
            .filter(|path| path.is_file())
            .collect();
        kernels.sort();
        if let Some(path) = kernels.pop() {
            return Ok(path);
        }
    }
    if let Ok(entries) = fs::read_dir(stage.join("boot")) {
        let mut vmlinuz: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().starts_with("vmlinuz"))
                    .unwrap_or(false)
            })
            .collect();
        vmlinuz.sort();
        if let Some(path) = vmlinuz.pop() {
            return Ok(path);
        }
    }
    let hint = match &spec.kernel {
        Some(KernelSection {
            package: Some(pkg), ..
        }) => format!("package '{}' did not install a kernel under /boot", pkg),
        _ => "set [kernel] path = \"/boot/vmlinuz-...\" or install a kernel package".to_string(),
    };
    bail!("no kernel image found in the staged root; {}", hint)
}

fn find_shell(root: &Path) -> Option<String> {
    for candidate in [
        "bin/sh",
        "usr/bin/sh",
        "bin/bash",
        "usr/bin/bash",
        "bin/ash",
        "usr/bin/ash",
    ] {
        if root.join(candidate).exists() {
            return Some(format!("/{}", candidate));
        }
    }
    None
}

fn ensure_init(spec: &ImageSpec, stage: &Path) -> Result<()> {
    let init_path = stage.join("init");
    if let Some(init) = &spec.init {
        if let Some(path) = &init.path {
            let path = expand_path(path);
            if !path.is_file() {
                bail!("init file not found: {}", path.display());
            }
            fs::copy(&path, &init_path)?;
            set_mode(&init_path, 0o755)?;
            return Ok(());
        }
    }
    if init_path.exists() {
        return Ok(());
    }
    let shell = find_shell(stage).ok_or_else(|| {
        anyhow!(
            "the image has no shell (/bin/sh, /usr/bin/bash) to run /init; \
             add a shell package or set [init] path"
        )
    })?;
    let script = format!(
        "#!{}\n\
         export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\n\
         if [ -x /bin/busybox ]; then /bin/busybox --install -s /bin 2>/dev/null || true; fi\n\
         mount -t proc proc /proc 2>/dev/null || true\n\
         mount -t sysfs sysfs /sys 2>/dev/null || true\n\
         mount -t devtmpfs devtmpfs /dev 2>/dev/null || true\n\
         mount -t tmpfs tmpfs /run 2>/dev/null || true\n\
         mount -t tmpfs tmpfs /tmp 2>/dev/null || true\n\
         depmod -a 2>/dev/null || true\n\
         modprobe virtio_net 2>/dev/null || true\n\
         modprobe e1000 2>/dev/null || true\n\
         exec {}\n",
        shell,
        init_command(spec)
    );
    write_file(stage, "init", &script, 0o755)?;
    Ok(())
}

fn write_grub_config(spec: &ImageSpec, path: &Path, stage: &Path) -> Result<()> {
    let cmdline = spec
        .kernel
        .as_ref()
        .map(|kernel| kernel.cmdline().to_string())
        .unwrap_or_else(|| "quiet loglevel=4 console=tty0".to_string());
    let title = spec.image.pretty_version();
    let mut config = String::new();
    config.push_str("set default=\"0\"\nset timeout=5\n\n");
    config.push_str(&format!(
        "menuentry \"{}\" {{\n    linux /boot/vmlinuz {}\n    initrd /boot/initrd.img\n}}\n\n",
        title, cmdline
    ));
    config.push_str(&format!(
        "menuentry \"{} (verbose)\" {{\n    linux /boot/vmlinuz {} loglevel=7\n    initrd /boot/initrd.img\n}}\n",
        title, cmdline
    ));
    if find_shell(stage).is_some() {
        config.push_str(&format!(
            "\nmenuentry \"{} (rescue shell)\" {{\n    linux /boot/vmlinuz {} init=/bin/sh\n    initrd /boot/initrd.img\n}}\n",
            title, cmdline
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, config)?;
    Ok(())
}

fn pack_initramfs(root: &Path, output: &Path) -> Result<()> {
    let output_str = output.to_string_lossy().to_string();
    // Force root ownership: the build may run as an unprivileged user, and a
    // setuid binary owned by that user would drop privileges inside the guest.
    let script = "find . -print0 | LC_ALL=C sort -z | cpio --null -o -H newc --owner=0:0 --quiet 2>/dev/null | gzip -9 > \"$CIT_MK_INITRD\"";
    let result = Command::new("sh")
        .arg("-c")
        .arg(script)
        .current_dir(root)
        .env("CIT_MK_INITRD", &output_str)
        .output()
        .context("build initramfs")?;
    if !result.status.success() {
        bail!(
            "failed to build initramfs (is cpio/gzip installed?):\n{}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    if !output.is_file() || fs::metadata(output)?.len() == 0 {
        bail!("initramfs was not created at {}", output.display());
    }
    Ok(())
}

fn move_tree(from: &Path, to: &Path) -> Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // `rename` fails across filesystems (for example when the temporary
    // directory is on tmpfs and the output is on disk). Directories need a
    // recursive copy; the ISO produced by `finish_iso` is a regular file.
    if fs::metadata(from)?.is_dir() {
        copy_tree(from, to)
    } else {
        if let Some(parent) = to.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        fs::copy(from, to)?;
        let _ = fs::remove_file(from);
        Ok(())
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    if let Ok(meta) = fs::metadata(from) {
        set_mode(to, meta.permissions().mode())?;
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            let link = fs::read_link(&source)?;
            std::os::unix::fs::symlink(link, &target)?;
        } else if file_type.is_dir() {
            copy_tree(&source, &target)?;
        } else {
            fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
// Ownership
// ═══════════════════════════════════════════════════════════════════════════

fn running_as_root() -> bool {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with("Uid:"))
                .and_then(|line| line.split_whitespace().nth(1).map(|s| s == "0"))
        })
        .unwrap_or(false)
}

fn chown_tree(root: &Path) -> Result<()> {
    if !running_as_root() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let _ = std::os::unix::fs::chown(entry.path(), Some(0), Some(0));
    }
    Ok(())
}

/// Give the default user ownership of their home directory after the tree has
/// been rooted.
fn chown_home(spec: &ImageSpec, root: &Path) -> Result<()> {
    if !running_as_root() {
        return Ok(());
    }
    let home = match (&spec.users.default_user, spec.users.home()) {
        (Some(_), Some(home)) => home,
        _ => return Ok(()),
    };
    let path = root.join(home.trim_start_matches('/'));
    if !path.is_dir() {
        return Ok(());
    }
    let uid = spec.users.uid();
    for entry in walkdir::WalkDir::new(&path).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let _ = std::os::unix::fs::chown(entry.path(), Some(uid), Some(uid));
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
// Lockfile
// ═══════════════════════════════════════════════════════════════════════════

#[derive(serde::Serialize, serde::Deserialize)]
struct LockFile {
    schema: u32,
    image: String,
    version: String,
    #[serde(default)]
    package: Vec<LockEntry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LockEntry {
    name: String,
    version: String,
    release: String,
    repo: String,
    filename: String,
    sha256: String,
    size: u64,
}

fn write_lock(
    spec: &ImageSpec,
    catalog: &Catalog,
    selected: &BTreeMap<String, Candidate>,
    path: &Path,
) -> Result<()> {
    let mut entries: Vec<LockEntry> = selected
        .values()
        .map(|candidate| LockEntry {
            name: candidate.name.clone(),
            version: candidate.pkg.version.clone(),
            release: candidate.pkg.release.clone(),
            repo: catalog.repos[candidate.repo_idx].name.clone(),
            filename: candidate.pkg.filename.clone(),
            sha256: candidate.pkg.sha256.clone(),
            size: candidate.pkg.size,
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let lock = LockFile {
        schema: 1,
        image: spec.image.id.clone(),
        version: spec.image.version.clone(),
        package: entries,
    };
    let content = toml::to_string_pretty(&lock)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, content).with_context(|| format!("write lockfile {}", path.display()))?;
    Ok(())
}

fn check_lock(
    spec: &ImageSpec,
    catalog: &Catalog,
    selected: &BTreeMap<String, Candidate>,
    path: &Path,
) -> Result<()> {
    let text =
        fs::read_to_string(path).with_context(|| format!("read lockfile {}", path.display()))?;
    let lock: LockFile =
        toml::from_str(&text).with_context(|| format!("parse lockfile {}", path.display()))?;
    if lock.image != spec.image.id {
        bail!(
            "lockfile is for image '{}' but the spec builds '{}'",
            lock.image,
            spec.image.id
        );
    }
    let locked: BTreeMap<&str, &LockEntry> = lock
        .package
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect();
    let mut problems = Vec::new();
    for candidate in selected.values() {
        match locked.get(candidate.name.as_str()) {
            None => problems.push(format!("'{}' is not in the lockfile", candidate.name)),
            Some(entry) => {
                if entry.version != candidate.pkg.version || entry.release != candidate.pkg.release
                {
                    problems.push(format!(
                        "'{}' resolved to {}-{} but the lockfile pins {}-{}",
                        candidate.name,
                        candidate.pkg.version,
                        candidate.pkg.release,
                        entry.version,
                        entry.release
                    ));
                } else if entry.sha256 != candidate.pkg.sha256 {
                    problems.push(format!(
                        "'{}' sha256 differs from the lockfile",
                        candidate.name
                    ));
                }
            }
        }
    }
    for name in locked.keys() {
        if !selected.contains_key(*name) {
            problems.push(format!(
                "'{}' is in the lockfile but no longer resolves",
                name
            ));
        }
    }
    if !problems.is_empty() {
        bail!(
            "lockfile is out of date (re-run with --lock):\n  {}",
            problems.join("\n  ")
        );
    }
    let _ = catalog;
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
// Command
// ═══════════════════════════════════════════════════════════════════════════

pub fn cmd_iso(options: IsoOptions) -> Result<()> {
    let spec = ImageSpec::load(&options.spec)?;
    let base = options
        .spec
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let catalog = load_catalog(&spec, &base)?;

    let mut roots: Vec<String> = spec.packages.requested().cloned().collect();
    if let Some(kernel) = &spec.kernel {
        if let Some(package) = &kernel.package {
            roots.push(package.clone());
        }
    }
    let excluded: BTreeSet<String> = spec.packages.exclude.iter().cloned().collect();
    // A distribution meta-package (Artix `base`, Alpine `alpine-base`) lists
    // packages the image deliberately excludes. An excluded *root* is an
    // error, but an excluded dependency is dropped: the spec has already
    // listed the pieces it wants instead.
    let requested_names: BTreeSet<String> = roots.iter().map(|r| parse_dep(r).0).collect();
    let selected = match resolve(&catalog, &roots, &excluded) {
        Ok(selected) => selected,
        Err(error) => {
            let message = error.to_string();
            let Some(rest) = message.strip_prefix("'") else {
                return Err(error);
            };
            let Some((name, _)) = rest.split_once("' is required by '") else {
                return Err(error);
            };
            if excluded.contains(name) && !requested_names.contains(name) {
                resolve(&catalog, &roots, &BTreeSet::new())?
            } else {
                return Err(error);
            }
        }
    };

    if options.locked {
        let lock = options
            .lock
            .as_ref()
            .ok_or_else(|| anyhow!("--locked requires --lock <FILE>"))?;
        check_lock(&spec, &catalog, &selected, lock)?;
    }

    print_plan(&spec, &catalog, &selected);

    if options.check {
        check_paths(&spec, &base)?;
        check_host_tools(spec.image.format)?;
        println!();
        println!("{}", "✓ Check passed.".green().bold());
        return Ok(());
    }

    if !options.locked {
        if let Some(lock) = &options.lock {
            write_lock(&spec, &catalog, &selected, lock)?;
            println!("{} lockfile written to {}", "✓".green(), lock.display());
        }
    }

    let output = options
        .output
        .clone()
        .unwrap_or_else(|| expand_path(&spec.image.output));

    // For `format = "rootfs"` the staged tree can live directly in a temp dir
    // next to the output; for ISO it is always temporary.
    let work = TempDir::new()?;
    let stage = work.path().join("root");
    println!();
    println!(
        "{} Staging {} {} into a flat root...",
        "::".bold(),
        selected.len(),
        package_noun(selected.len())
    );
    let _tree = stage_image(&catalog, &selected, &stage, options.jobs)?;
    link_shared_libraries(&stage)?;
    write_etc(&spec, &stage)?;
    apply_files(&spec, &base, &stage)?;
    include_repo(&spec, &catalog, &selected, &stage)?;
    chown_tree(&stage)?;
    chown_home(&spec, &stage)?;

    verify_stage(&spec, &stage)?;
    println!("{} staged root verified", "✓".green());

    match spec.image.format {
        Format::Rootfs => {
            finish_rootfs(&output, &stage, options.force)?;
            println!(
                "{} rootfs written to {}",
                "✓".green().bold(),
                output.display()
            );
        }
        Format::Iso => {
            finish_iso(&spec, &stage, &output, options.force)?;
            let size = fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
            println!(
                "{} ISO written to {} ({})",
                "✓".green().bold(),
                output.display(),
                format_size(size)
            );
        }
    }

    Ok(())
}

fn print_plan(spec: &ImageSpec, catalog: &Catalog, selected: &BTreeMap<String, Candidate>) {
    println!(
        "{} Image {} ({}, {}, {})",
        "::".bold(),
        spec.image.pretty_version(),
        spec.image.arch,
        spec.image.format.as_str(),
        spec.image.id
    );
    println!(
        "{} {} enabled repositor{}",
        "::".bold(),
        catalog.repos.len(),
        if catalog.repos.len() == 1 { "y" } else { "ies" }
    );

    let mut total = 0u64;
    println!();
    println!(
        "  {:<32} {:<20} {:<16} {:>10}",
        "PACKAGE".bold(),
        "VERSION".bold(),
        "REPOSITORY".bold(),
        "SIZE".bold()
    );
    for candidate in selected.values() {
        let repo = &catalog.repos[candidate.repo_idx];
        total += candidate.pkg.size;
        println!(
            "  {:<32} {:<20} {:<16} {:>10}",
            truncate(&candidate.name, 32),
            truncate(
                &format!("{}-{}", candidate.pkg.version, candidate.pkg.release),
                20
            ),
            truncate(&repo.name, 16),
            if repo.stage {
                format_size(candidate.pkg.size)
            } else {
                format!("{} (not staged)", format_size(candidate.pkg.size))
            }
        );
    }
    println!();
    println!(
        "{} {} {}, {} total",
        "::".bold(),
        selected.len(),
        package_noun(selected.len()),
        format_size(total)
    );
}

fn check_paths(spec: &ImageSpec, base: &Path) -> Result<()> {
    if let Some(kernel) = &spec.kernel {
        if let Some(path) = &kernel.path {
            let path = expand_path(path);
            if !path.is_file() {
                bail!("kernel image not found: {}", path.display());
            }
            println!("  {} kernel {}", "✓".green(), path.display());
        } else if let Some(package) = &kernel.package {
            println!("  {} kernel from package '{}'", "✓".green(), package);
        } else {
            println!(
                "  {} no [kernel] path/package; the kernel must be staged under /boot",
                "•".dimmed()
            );
        }
    }
    if let Some(init) = &spec.init {
        if let Some(path) = &init.path {
            let path = expand_path(path);
            if !path.is_file() {
                bail!("init file not found: {}", path.display());
            }
            println!("  {} init {}", "✓".green(), path.display());
        }
    }
    for (destination, source) in &spec.files {
        let expanded = expand_path(source);
        let source = if expanded.is_absolute() {
            expanded
        } else {
            base.join(expanded)
        };
        if !source.is_file() {
            bail!(
                "[files] source for '{}' not found: {}",
                destination,
                source.display()
            );
        }
        println!(
            "  {} file {} → {}",
            "✓".green(),
            source.display(),
            destination
        );
    }
    Ok(())
}

fn check_host_tools(format: Format) -> Result<()> {
    let mut missing = Vec::new();
    let mut tools = vec!["sh"];
    if format == Format::Iso {
        tools.extend([
            "cpio",
            "gzip",
            "readelf",
            "depmod",
            "grub-mkrescue",
            "xorriso",
            "mformat",
            "mcopy",
        ]);
    }
    for tool in &tools {
        if Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {} >/dev/null 2>&1", tool))
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
        {
            println!("  {} {}", "✓".green(), tool);
        } else {
            missing.push(*tool);
            println!("  {} {}", "✗".red(), tool);
        }
    }
    if !missing.is_empty() {
        bail!(
            "missing host tools for format '{}': {}",
            format.as_str(),
            missing.join(", ")
        );
    }
    Ok(())
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        format!("{:<width$}", text, width = width)
    } else {
        let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Citpkg, DepsSection, NamespacesSection, PackageSection, TiersSection};
    use std::io::Write;

    fn manifest(name: &str, depends: &[&str]) -> Citpkg {
        Citpkg {
            package: PackageSection {
                name: name.to_string(),
                version: "1.0".to_string(),
                release: "1".to_string(),
                arch: "x86_64".to_string(),
                license: "MIT".to_string(),
                description: "test package".to_string(),
                homepage: String::new(),
                maintainer: String::new(),
                build_date: 0,
                source: String::new(),
                source_url: String::new(),
                source_sha256: String::new(),
                suffix: "cit".to_string(),
            },
            tiers: TiersSection::default(),
            dependencies: DepsSection {
                runtime: depends.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            },
            namespaces: NamespacesSection::default(),
            cgroups: None,
            hooks: None,
            services: None,
            files: std::collections::BTreeMap::new(),
        }
    }

    fn write_package(path: &Path, manifest: &Citpkg, files: &[(&str, &[u8])]) -> Result<()> {
        let out = fs::File::create(path)?;
        let zstd = zstd::Encoder::new(out, 3)?;
        let mut tar = tar::Builder::new(zstd);

        let text = toml::to_string_pretty(manifest)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "CITPKG", text.as_bytes())?;

        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, format!("data/{}", name), *content)?;
        }

        tar.finish()?;
        let zstd = tar.into_inner()?;
        zstd.finish()?;
        Ok(())
    }

    fn candidate(
        repo_idx: usize,
        name: &str,
        version: &str,
        depends: &[&str],
        provides: &[&str],
    ) -> Candidate {
        Candidate {
            repo_idx,
            name: name.to_string(),
            pkg: PackageMeta {
                version: version.to_string(),
                release: "1".to_string(),
                filename: format!("{}-{}-1-x86_64.citpkg", name, version),
                sha256: String::new(),
                size: 0,
                depends: depends.iter().map(|s| s.to_string()).collect(),
                provides: provides.iter().map(|s| s.to_string()).collect(),
                conflicts: Vec::new(),
            },
        }
    }

    fn catalog(repos: Vec<(&str, i64, Vec<Candidate>)>) -> Catalog {
        let mut cat = Catalog {
            repos: Vec::new(),
            by_name: BTreeMap::new(),
            by_provides: BTreeMap::new(),
        };
        for (idx, (name, priority, candidates)) in repos.into_iter().enumerate() {
            cat.repos.push(Repo {
                name: name.to_string(),
                priority,
                stage: true,
                source: RepoSource::Local(PathBuf::new()),
            });
            for mut item in candidates {
                item.repo_idx = idx;
                cat.by_name
                    .entry(item.name.clone())
                    .or_default()
                    .push(item.clone());
                for provide in &item.pkg.provides {
                    let (name, _) = parse_dep(provide);
                    cat.by_provides.entry(name).or_default().push(item.clone());
                }
            }
        }
        cat
    }

    #[test]
    fn version_compare_handles_numbers_and_text() {
        assert_eq!(compare_versions("1.10", "1.9"), Ordering::Greater);
        assert_eq!(compare_versions("2.0", "2.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0a", "1.0"), Ordering::Greater);
    }

    #[test]
    fn dependency_strings_are_parsed() {
        assert_eq!(parse_dep("bash"), ("bash".to_string(), None));
        assert_eq!(parse_dep("bash>=5.2"), ("bash".to_string(), None));
        assert_eq!(
            parse_dep("extra/tool>=1"),
            ("tool".to_string(), Some("extra".to_string()))
        );
        assert_eq!(parse_dep("foo (>= 1.0)"), ("foo".to_string(), None));
    }

    #[test]
    fn patterns_and_volatile_paths() {
        assert!(matches_pattern("linux-cachyos", "linux-*"));
        assert!(!matches_pattern("linux", "linux-*"));
        assert!(volatile_path("usr/share/info/dir"));
        assert!(!volatile_path("usr/bin/bash"));
    }

    #[test]
    fn resolution_prefers_repository_priority_over_version() {
        let cat = catalog(vec![
            ("stable", 20, vec![candidate(0, "tool", "1.0", &[], &[])]),
            ("edge", 10, vec![candidate(1, "tool", "2.0", &[], &[])]),
        ]);
        let selected = resolve(&cat, &["tool".to_string()], &BTreeSet::new()).unwrap();
        assert_eq!(selected["tool"].pkg.version, "1.0");
    }

    #[test]
    fn explicit_roots_win_over_higher_priority_virtual_providers() {
        let cat = catalog(vec![
            (
                "system",
                20,
                vec![candidate(0, "elogind-s6", "1", &[], &["init-logind"])],
            ),
            (
                "world",
                5,
                vec![candidate(1, "elogind-runit", "1", &[], &["init-logind"])],
            ),
        ]);
        let selected = resolve(&cat, &["elogind-runit".to_string()], &BTreeSet::new()).unwrap();
        assert!(selected.contains_key("elogind-runit"));
        assert!(!selected.contains_key("elogind-s6"));
    }

    #[test]
    fn human_sizes_parse_for_lockfiles() {
        assert_eq!(parse_size("100 B"), 100);
        assert_eq!(parse_size("1.5 MiB"), 1_572_864);
        assert_eq!(parse_size("2 GiB"), 2_147_483_648);
        assert_eq!(parse_size("???"), 0);
    }

    #[test]
    fn resolution_honours_repo_pins() {
        let cat = catalog(vec![
            ("stable", 20, vec![candidate(0, "tool", "1.0", &[], &[])]),
            ("edge", 10, vec![candidate(1, "tool", "2.0", &[], &[])]),
        ]);
        let selected = resolve(&cat, &["edge/tool".to_string()], &BTreeSet::new()).unwrap();
        assert_eq!(selected["tool"].pkg.version, "2.0");
    }

    #[test]
    fn resolution_follows_dependencies_and_provides() {
        let cat = catalog(vec![(
            "core",
            10,
            vec![
                candidate(0, "app", "1.0", &["libfoo"], &[]),
                candidate(0, "libfoo-provider", "1.0", &[], &["libfoo"]),
            ],
        )]);
        let selected = resolve(&cat, &["app".to_string()], &BTreeSet::new()).unwrap();
        assert!(selected.contains_key("app"));
        assert!(selected.contains_key("libfoo-provider"));
    }

    #[test]
    fn resolution_reports_missing_and_excluded_dependencies() {
        let cat = catalog(vec![(
            "core",
            10,
            vec![candidate(0, "app", "1.0", &["ghost"], &[])],
        )]);
        let error = resolve(&cat, &["app".to_string()], &BTreeSet::new()).unwrap_err();
        assert!(error.to_string().contains("ghost"));

        let mut excluded = BTreeSet::new();
        excluded.insert("app".to_string());
        let error = resolve(&cat, &["app".to_string()], &excluded).unwrap_err();
        assert!(error.to_string().contains("exclude"));
    }

    #[test]
    fn tree_rejects_conflicting_files() {
        let mut tree = Tree::new(PathBuf::from("/tmp/unused"));
        tree.register("usr/bin/tool", "a", "file:one").unwrap();
        assert!(tree.register("usr/bin/tool", "b", "file:two").is_err());
        // Identical content is shared harmlessly.
        tree.register("usr/bin/tool", "b", "file:one").unwrap();
        // Generated caches are allowed to differ.
        tree.register("usr/share/info/dir", "a", "file:one")
            .unwrap();
        tree.register("usr/share/info/dir", "b", "file:two")
            .unwrap();
    }

    #[test]
    fn safe_join_rejects_traversal() {
        assert!(safe_join(Path::new("/root"), Path::new("../escape")).is_err());
        assert!(safe_join(Path::new("/root"), Path::new("/abs")).is_err());
        assert!(safe_join(Path::new("/root"), Path::new("usr/bin/x")).is_ok());
    }

    #[test]
    fn rootfs_image_is_staged() {
        let work = TempDir::new().unwrap();
        let repo = work.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        write_package(
            &repo.join("base-1.0-1-x86_64.citpkg"),
            &manifest("base", &[]),
            &[
                ("usr/bin/tool", b"#!/bin/sh\necho ok\n"),
                ("etc/sudoers", b"root ALL=(ALL:ALL) ALL\n"),
            ],
        )
        .unwrap();
        crate::cmd_index(&repo, &repo.join("index.toml"), Some("test/core"), "x86_64").unwrap();

        let output = work.path().join("out");
        let spec = work.path().join("spec.toml");
        let mut file = fs::File::create(&spec).unwrap();
        write!(
            file,
            r#"
schema = 1

[image]
id = "test"
pretty_name = "TestOS"
version = "0.1"
format = "rootfs"
output = "{}"
logo = "test-logo"

[repos]
core = {{ url = "{}", priority = 10 }}

[packages]
base = ["base"]
"#,
            output.display(),
            repo.display()
        )
        .unwrap();
        drop(file);

        cmd_iso(IsoOptions {
            spec,
            check: false,
            lock: None,
            locked: false,
            force: true,
            output: None,
            jobs: None,
        })
        .unwrap();

        assert!(output.join("usr/bin/tool").is_file());
        let os_release = fs::read_to_string(output.join("etc/os-release")).unwrap();
        assert!(os_release.contains("PRETTY_NAME=\"TestOS 0.1\""));
        assert!(os_release.contains("LOGO=\"test-logo\""));
        assert_eq!(
            os_release,
            fs::read_to_string(output.join("usr/lib/os-release")).unwrap()
        );
        assert!(output.join("etc/passwd").is_file());
        assert!(output.join("etc/cit.conf").is_file());
        let sudoers = fs::read_to_string(output.join("etc/sudoers.d/10-wheel")).unwrap();
        assert_eq!(sudoers, "%wheel ALL=(ALL:ALL) ALL\n");
    }

    #[test]
    fn check_does_not_write_the_output() {
        let work = TempDir::new().unwrap();
        let repo = work.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        write_package(
            &repo.join("base-1.0-1-x86_64.citpkg"),
            &manifest("base", &[]),
            &[("usr/bin/tool", b"x")],
        )
        .unwrap();
        crate::cmd_index(&repo, &repo.join("index.toml"), Some("test/core"), "x86_64").unwrap();

        let output = work.path().join("out");
        let spec = work.path().join("spec.toml");
        fs::write(
            &spec,
            format!(
                "schema = 1\n[image]\nid=\"t\"\npretty_name=\"T\"\nversion=\"1\"\nformat=\"rootfs\"\noutput=\"{}\"\n[repos]\ncore={{url=\"{}\"}}\n[packages]\nbase=[\"base\"]\n",
                output.display(),
                repo.display()
            ),
        )
        .unwrap();

        cmd_iso(IsoOptions {
            spec,
            check: true,
            lock: None,
            locked: false,
            force: false,
            output: None,
            jobs: None,
        })
        .unwrap();
        assert!(!output.exists());
    }

    #[test]
    fn lockfile_round_trips() {
        let cat = catalog(vec![(
            "core",
            10,
            vec![candidate(0, "app", "1.0", &[], &[])],
        )]);
        let selected = resolve(&cat, &["app".to_string()], &BTreeSet::new()).unwrap();
        let work = TempDir::new().unwrap();
        let spec = ImageSpec::load(&write_spec(work.path())).unwrap();
        let lock = work.path().join("image.lock");
        write_lock(&spec, &cat, &selected, &lock).unwrap();
        check_lock(&spec, &cat, &selected, &lock).unwrap();
    }

    #[test]
    fn shared_libraries_are_reachable_from_the_loader_path() {
        let work = TempDir::new().unwrap();
        let root = work.path();
        fs::create_dir_all(root.join("lib64")).unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::create_dir_all(root.join("usr/lib")).unwrap();
        fs::write(root.join("lib64/ld-linux-x86-64.so.2"), b"loader").unwrap();
        fs::write(root.join("lib64/libc.so.6"), b"libc").unwrap();
        fs::write(root.join("lib/libblkid.so.1"), b"blkid").unwrap();
        fs::write(root.join("usr/lib/libtinfo.so.6"), b"tinfo").unwrap();
        fs::write(root.join("usr/lib/libtinfo.so"), b"dev").unwrap();
        fs::create_dir_all(root.join("usr/lib/pkgconfig")).unwrap();

        link_shared_libraries(root).unwrap();

        assert_eq!(
            fs::read_link(root.join("lib64/libblkid.so.1")).unwrap(),
            PathBuf::from("/lib/libblkid.so.1")
        );
        assert_eq!(
            fs::read_link(root.join("lib64/libtinfo.so.6")).unwrap(),
            PathBuf::from("/usr/lib/libtinfo.so.6")
        );
        // Existing libraries are not replaced.
        assert_eq!(fs::read(root.join("lib64/libc.so.6")).unwrap(), b"libc");
        // Directories are ignored.
        assert!(!root.join("lib64/pkgconfig").exists());
    }

    fn write_spec(dir: &Path) -> PathBuf {
        let path = dir.join("spec.toml");
        fs::write(
            &path,
            "schema = 1\n[image]\nid=\"t\"\npretty_name=\"T\"\nversion=\"1\"\noutput=\"out\"\n[packages]\nbase=[\"app\"]\n",
        )
        .unwrap();
        path
    }
}
