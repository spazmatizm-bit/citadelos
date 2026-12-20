//! Dependency planning for the standalone installer.
//!
//! `citstrap` resolves a small, explicit package set (base, kernel, init,
//! bootloader, …) into a full installation closure. Unlike the user-facing
//! `cit install` resolver this one works against a *selected* repository list
//! and understands virtual dependencies (`init-logind`, `libfoo.so=1-64`), so
//! Artix's `base` meta package can be installed with runit instead of systemd.

use crate::repo::Package;
use std::collections::{BTreeSet, HashMap, HashSet};

/// A dependency that could not be resolved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolveError {
    pub missing: Vec<String>,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unresolved dependencies: {}", self.missing.join(", "))
    }
}

impl std::error::Error for ResolveError {}

/// Strip a version constraint from a dependency string.
///
/// `glibc>=2.38` → `glibc`, `libssl.so=3-64` → `libssl.so`,
/// `foo<2` → `foo`. A bare name is returned unchanged.
pub fn dependency_base(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let base = raw.split(['<', '>', '=']).next().unwrap_or(raw).trim();
    // Optional dependency markers (`foo: description`) never appear in
    // DEPENDS, but stripping them keeps this tolerant of hand-written lists.
    let base = base.split(':').next().unwrap_or(base).trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_string())
    }
}

fn normalized_provide(raw: &str) -> Option<String> {
    dependency_base(raw)
}

/// Expand package-group roots into their member package names.
fn expand_groups(
    roots: &[String],
    packages: &[Package],
    by_name: &HashMap<&str, usize>,
    by_provide: &HashMap<String, Vec<usize>>,
    by_group: &HashMap<&str, Vec<usize>>,
) -> Vec<String> {
    let mut expanded = Vec::new();
    for root in roots {
        let Some(base) = dependency_base(root) else {
            continue;
        };
        if by_name.contains_key(base.as_str()) || by_provide.contains_key(&base) {
            expanded.push(root.clone());
        } else if let Some(members) = by_group.get(base.as_str()) {
            for index in members {
                expanded.push(packages[*index].name.clone());
            }
        } else {
            expanded.push(root.clone());
        }
    }
    expanded
}

/// Resolve `roots` into an ordered installation closure.
///
/// Packages are returned dependencies-first so scriptlets see their runtime
/// dependencies. When several packages provide the same virtual name the
/// resolver prefers:
///
/// 1. an exact package with that name;
/// 2. a provider whose name contains `init_hint` (e.g. `runit`);
/// 3. the provider that appears first in the repository list.
pub fn resolve(
    roots: &[String],
    packages: &[Package],
    init_hint: Option<&str>,
) -> Result<Vec<Package>, ResolveError> {
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    let mut by_provide: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_group: HashMap<&str, Vec<usize>> = HashMap::new();

    for (index, pkg) in packages.iter().enumerate() {
        by_name.entry(pkg.name.as_str()).or_insert(index);
        for group in &pkg.groups {
            let entry = by_group.entry(group.as_str()).or_default();
            if !entry.contains(&index) {
                entry.push(index);
            }
        }
        for provide in &pkg.provides {
            if let Some(name) = normalized_provide(provide) {
                let entry = by_provide.entry(name).or_default();
                if !entry.contains(&index) {
                    entry.push(index);
                }
            }
        }
    }

    // A root may name a package group (`lxqt`) instead of a single package.
    // Expand those before dependency walking so image specs can use the same
    // group names as pacman.
    let roots = expand_groups(roots, packages, &by_name, &by_provide, &by_group);

    // An explicitly requested package must satisfy the virtual dependencies it
    // provides, even when another provider appears earlier in the repository
    // list. This is what keeps `elogind-runit` from pulling in `seatd-runit`
    // for `init-logind`.
    let mut overrides: HashMap<String, usize> = HashMap::new();
    for root in &roots {
        let Some(base) = dependency_base(root) else {
            continue;
        };
        let Some(&index) = by_name.get(base.as_str()) else {
            continue;
        };
        for provide in &packages[index].provides {
            if let Some(name) = normalized_provide(provide) {
                overrides.entry(name).or_insert(index);
            }
        }
    }

    let find = |raw: &str| -> Option<usize> {
        let base = dependency_base(raw)?;
        if let Some(&index) = by_name.get(base.as_str()) {
            return Some(index);
        }
        if let Some(&index) = overrides.get(&base) {
            return Some(index);
        }
        let providers = by_provide.get(&base)?;
        let wanted = raw.trim();
        let mut candidates: Vec<usize> = providers.clone();
        candidates.sort_by_key(|&index| {
            let provider = &packages[index];
            // Prefer the provider that advertises the exact virtual version
            // requested (`libavcodec.so=63-64`) over any provider of the base
            // soname. Otherwise a bundled variant such as ffmpeg-redist-full
            // can win and drag in dependencies the real package does not have.
            let not_exact = !provider.provides.iter().any(|p| p.trim() == wanted);
            let init_rank = match init_hint {
                Some(hint) if provider.name.contains(hint) => 0,
                Some(_) => 1,
                None => 0,
            };
            (not_exact, init_rank, index)
        });
        candidates.first().copied()
    };

    let mut order: Vec<Package> = Vec::new();
    let mut chosen: HashSet<String> = HashSet::new();
    let mut visiting: HashSet<String> = HashSet::new();
    let mut missing: BTreeSet<String> = BTreeSet::new();

    // Explicit roots are installed even when a dependency would have pulled a
    // different provider of the same virtual name.
    for root in &roots {
        visit(
            root,
            packages,
            &find,
            &mut chosen,
            &mut visiting,
            &mut order,
            &mut missing,
            0,
        );
    }

    if !missing.is_empty() {
        return Err(ResolveError {
            missing: missing.into_iter().collect(),
        });
    }

    Ok(order)
}

#[allow(clippy::too_many_arguments)]
fn visit(
    name: &str,
    packages: &[Package],
    find: &impl Fn(&str) -> Option<usize>,
    chosen: &mut HashSet<String>,
    visiting: &mut HashSet<String>,
    order: &mut Vec<Package>,
    missing: &mut BTreeSet<String>,
    depth: usize,
) {
    let Some(base) = dependency_base(name) else {
        return;
    };
    let Some(index) = find(name) else {
        missing.insert(base);
        return;
    };
    let pkg = &packages[index];

    if chosen.contains(&pkg.name) {
        return;
    }
    // A dependency cycle is harmless here: the package is already being
    // visited further up the stack and will be emitted once its children are.
    if visiting.contains(&pkg.name) || depth > 64 {
        return;
    }

    visiting.insert(pkg.name.clone());
    for dependency in &pkg.dependencies {
        visit(
            dependency,
            packages,
            find,
            chosen,
            visiting,
            order,
            missing,
            depth + 1,
        );
    }
    visiting.remove(&pkg.name);

    if chosen.insert(pkg.name.clone()) {
        order.push(pkg.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, deps: &[&str], provides: &[&str]) -> Package {
        Package {
            name: name.to_string(),
            version: "1.0-1".to_string(),
            repo: "test/system".to_string(),
            size: None,
            license: None,
            dependencies: deps.iter().map(|d| d.to_string()).collect(),
            provides: provides.iter().map(|p| p.to_string()).collect(),
            filename: None,
            sha256: None,
            groups: Vec::new(),
            conflicts: Vec::new(),
        }
    }

    fn names(plan: &[Package]) -> Vec<&str> {
        plan.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn dependency_bases_are_normalized() {
        assert_eq!(dependency_base("glibc>=2.38").as_deref(), Some("glibc"));
        assert_eq!(
            dependency_base("libssl.so=3-64").as_deref(),
            Some("libssl.so")
        );
        assert_eq!(dependency_base("foo<2").as_deref(), Some("foo"));
        assert_eq!(dependency_base("  bash ").as_deref(), Some("bash"));
        assert_eq!(dependency_base(""), None);
    }

    #[test]
    fn resolves_dependencies_before_dependents() {
        let packages = vec![
            pkg("app", &["lib"], &[]),
            pkg("lib", &["core"], &[]),
            pkg("core", &[], &[]),
        ];
        let plan = resolve(&["app".to_string()], &packages, None).unwrap();
        assert_eq!(names(&plan), ["core", "lib", "app"]);
    }

    #[test]
    fn expands_package_groups() {
        let mut panel = pkg("lxqt-panel", &["lib"], &[]);
        panel.groups = vec!["lxqt".to_string()];
        let mut session = pkg("lxqt-session", &[], &[]);
        session.groups = vec!["lxqt".to_string()];
        let packages = vec![panel, session, pkg("lib", &[], &[])];

        let plan = resolve(&["lxqt".to_string()], &packages, None).unwrap();
        assert_eq!(names(&plan), ["lib", "lxqt-panel", "lxqt-session"]);
    }

    #[test]
    fn virtual_dependencies_use_providers() {
        let packages = vec![
            pkg("base", &["init-logind", "sh"], &[]),
            pkg("elogind-s6", &[], &["init-logind"]),
            pkg("elogind-runit", &[], &["init-logind"]),
            pkg("bash", &[], &["sh"]),
        ];
        let plan = resolve(&["base".to_string()], &packages, Some("runit")).unwrap();
        let names = names(&plan);
        assert!(names.contains(&"elogind-runit"));
        assert!(!names.contains(&"elogind-s6"));
        assert!(names.contains(&"bash"));
    }

    #[test]
    fn explicit_roots_win_over_virtual_providers() {
        let packages = vec![
            pkg("base", &["init-logind"], &[]),
            pkg("elogind-s6", &[], &["init-logind"]),
            pkg("seatd-runit", &[], &["init-logind"]),
        ];
        let plan = resolve(
            &["base".to_string(), "seatd-runit".to_string()],
            &packages,
            Some("runit"),
        )
        .unwrap();
        let names = names(&plan);
        assert!(names.contains(&"seatd-runit"));
        assert!(!names.contains(&"elogind-s6"));
    }

    #[test]
    fn explicit_provider_beats_earlier_provider() {
        let packages = vec![
            pkg("base", &["init-logind"], &[]),
            pkg("seatd-runit", &[], &["init-logind"]),
            pkg("elogind-runit", &[], &["init-logind"]),
        ];
        let plan = resolve(
            &["base".to_string(), "elogind-runit".to_string()],
            &packages,
            Some("runit"),
        )
        .unwrap();
        let names = names(&plan);
        assert!(names.contains(&"elogind-runit"));
        assert!(!names.contains(&"seatd-runit"));
    }

    #[test]
    fn sonames_match_provides() {
        let packages = vec![
            pkg("app", &["libssl.so=3-64"], &[]),
            pkg("openssl", &[], &["libssl.so=3-64", "libcrypto.so=3-64"]),
        ];
        let plan = resolve(&["app".to_string()], &packages, None).unwrap();
        assert_eq!(names(&plan), ["openssl", "app"]);
    }

    #[test]
    fn exact_soname_version_beats_an_earlier_bundled_provider() {
        // `mpv` wants libavcodec.so=63-64. ffmpeg-redist-full also provides a
        // libavcodec soname, but an older one, and pulls a stale `celt`
        // dependency. The exact match must win regardless of package order.
        let packages = vec![
            pkg("ffmpeg-redist-full", &["celt"], &["libavcodec.so=59-64"]),
            pkg("ffmpeg", &[], &["libavcodec.so=63-64"]),
            pkg("mpv", &["libavcodec.so=63-64"], &[]),
        ];
        let plan = resolve(&["mpv".to_string()], &packages, None).unwrap();
        assert_eq!(names(&plan), ["ffmpeg", "mpv"]);
    }

    #[test]
    fn cycles_terminate() {
        let packages = vec![pkg("a", &["b"], &[]), pkg("b", &["a"], &[])];
        let plan = resolve(&["a".to_string()], &packages, None).unwrap();
        assert_eq!(plan.len(), 2);
    }

    #[test]
    fn missing_dependencies_are_reported() {
        let packages = vec![pkg("app", &["does-not-exist"], &[])];
        let err = resolve(&["app".to_string()], &packages, None).unwrap_err();
        assert_eq!(err.missing, ["does-not-exist"]);
    }
}
