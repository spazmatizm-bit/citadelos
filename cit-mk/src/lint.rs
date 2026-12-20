//! `cit-mk lint` — repository policy and consistency checks.
//!
//! Unlike `verify`, which proves that packages match their manifests and the
//! index, `lint` reasons about the repository as a whole: dependency closure,
//! conflicts, duplicate files, dangling symlinks and metadata quality.

use crate::{package_noun, packages_in, read_citpkg, FileEntry};
use anyhow::Result;
use colored::*;
use std::collections::BTreeMap;
use std::path::{Component, Path};

struct Info {
    name: String,
    filename: String,
    depends: Vec<String>,
    provides: Vec<String>,
    conflicts: Vec<String>,
    files: BTreeMap<String, FileEntry>,
}

struct Issue {
    package: String,
    message: String,
    error: bool,
}

pub fn cmd_lint(repo: &Path, strict: bool) -> Result<()> {
    let packages = packages_in(repo)?;
    println!(
        "{} Linting {} {} in {}",
        "::".bold(),
        packages.len(),
        package_noun(packages.len()),
        repo.display()
    );
    if packages.is_empty() {
        println!("{}", "No .citpkg files found.".yellow());
        return Ok(());
    }

    let mut issues: Vec<Issue> = Vec::new();
    let mut infos: BTreeMap<String, Info> = BTreeMap::new();
    let mut by_filename: BTreeMap<String, String> = BTreeMap::new();

    for pkg_path in &packages {
        let filename = pkg_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let manifest = match read_citpkg(pkg_path) {
            Ok(manifest) => manifest,
            Err(error) => {
                issues.push(Issue {
                    package: filename,
                    message: format!("cannot read manifest: {}", error),
                    error: true,
                });
                continue;
            }
        };

        let name = manifest.package.name.trim().to_string();
        if name.is_empty() {
            issues.push(Issue {
                package: filename,
                message: "empty package name".to_string(),
                error: true,
            });
            continue;
        }
        if !filename.starts_with(&format!("{}-", name)) {
            issues.push(Issue {
                package: filename.clone(),
                message: format!("filename does not start with the package name '{}'", name),
                error: true,
            });
        }
        if let Some(previous) = by_filename.insert(filename.clone(), name.clone()) {
            let _ = previous;
            issues.push(Issue {
                package: filename.clone(),
                message: format!("duplicate package name '{}'", name),
                error: true,
            });
        }
        if infos.contains_key(&name) {
            issues.push(Issue {
                package: name.clone(),
                message: format!(
                    "two packages share the name '{}' ({} and {})",
                    name, infos[&name].filename, filename
                ),
                error: true,
            });
            continue;
        }

        if manifest.package.version.trim().is_empty() {
            issues.push(Issue {
                package: name.clone(),
                message: "empty version".to_string(),
                error: true,
            });
        }
        if manifest.package.description.trim().is_empty() {
            issues.push(Issue {
                package: name.clone(),
                message: "empty description".to_string(),
                error: false,
            });
        }
        if manifest.package.license.trim().is_empty() {
            issues.push(Issue {
                package: name.clone(),
                message: "empty license".to_string(),
                error: false,
            });
        }
        if manifest.package.homepage.trim().is_empty() {
            issues.push(Issue {
                package: name.clone(),
                message: "empty homepage".to_string(),
                error: false,
            });
        }
        infos.insert(
            name.clone(),
            Info {
                name,
                filename,
                depends: manifest.dependencies.runtime,
                provides: manifest.dependencies.provides,
                conflicts: manifest.dependencies.conflicts,
                files: manifest.files,
            },
        );
    }

    // Union of every file in the repository, used for absolute symlinks and
    // for files that legitimately live in a dependency.
    let mut union: BTreeMap<String, String> = BTreeMap::new();
    let mut owners: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for info in infos.values() {
        for (rel, entry) in &info.files {
            if is_directory_record(entry) {
                continue;
            }
            let signature = signature(entry);
            union
                .entry(rel.clone())
                .or_insert_with(|| signature.clone());
            owners
                .entry(rel.clone())
                .or_default()
                .push((info.name.clone(), signature));
        }
    }

    let mut provided: BTreeMap<String, String> = BTreeMap::new();
    for info in infos.values() {
        provided
            .entry(info.name.clone())
            .or_insert_with(|| info.name.clone());
        for provide in &info.provides {
            let (name, _) = parse_dep(provide);
            if !name.is_empty() {
                provided.entry(name).or_insert_with(|| info.name.clone());
            }
        }
    }

    for info in infos.values() {
        for dep in &info.depends {
            let (name, _) = parse_dep(dep);
            if name.is_empty() {
                continue;
            }
            if !provided.contains_key(&name) {
                issues.push(Issue {
                    package: info.name.clone(),
                    message: format!("dependency '{}' is not provided by this repository", name),
                    error: false,
                });
            }
        }

        for conflict in &info.conflicts {
            let (name, _) = parse_dep(conflict);
            if let Some(other) = infos.get(&name) {
                if other.name != info.name {
                    issues.push(Issue {
                        package: info.name.clone(),
                        message: format!("conflicts with '{}'", other.name),
                        error: true,
                    });
                }
            }
        }

        for (rel, entry) in &info.files {
            if is_directory_record(entry) {
                continue;
            }
            if !entry.is_symlink {
                continue;
            }
            let target = match &entry.symlink_target {
                Some(target) => target,
                None => {
                    issues.push(Issue {
                        package: info.name.clone(),
                        message: format!("symlink without a target: {}", rel),
                        error: true,
                    });
                    continue;
                }
            };
            match resolve_link(rel, target) {
                None => issues.push(Issue {
                    package: info.name.clone(),
                    message: format!("symlink escapes the package root: {} -> {}", rel, target),
                    error: true,
                }),
                Some(resolved) => {
                    if !exists_in(&union, &resolved) {
                        issues.push(Issue {
                            package: info.name.clone(),
                            message: format!("dangling symlink: {} -> {}", rel, target),
                            error: false,
                        });
                    }
                }
            }
        }
    }

    // Duplicate files across packages.
    for (rel, holders) in &owners {
        if is_volatile(rel) {
            continue;
        }
        let unique: std::collections::BTreeSet<&str> =
            holders.iter().map(|(_, sig)| sig.as_str()).collect();
        if holders.len() > 1 {
            let names: Vec<&str> = holders.iter().map(|(name, _)| name.as_str()).collect();
            if unique.len() > 1 {
                issues.push(Issue {
                    package: names.join(", "),
                    message: format!("/{} has conflicting content", rel),
                    error: true,
                });
            } else {
                issues.push(Issue {
                    package: names.join(", "),
                    message: format!("/{} is shipped by multiple packages", rel),
                    error: false,
                });
            }
        }
    }

    issues.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then_with(|| a.message.cmp(&b.message))
    });

    for issue in &issues {
        let marker = if issue.error {
            "✗".red()
        } else {
            "⚠".yellow()
        };
        println!("  {} {}: {}", marker, issue.package, issue.message);
    }

    let errors = issues.iter().filter(|issue| issue.error).count();
    let warnings = issues.len() - errors;
    println!();
    if errors == 0 && (warnings == 0 || !strict) {
        println!(
            "{} {} {}, {} error{}, {} warning{}.",
            "✓".green().bold(),
            infos.len(),
            package_noun(infos.len()),
            errors,
            if errors == 1 { "" } else { "s" },
            warnings,
            if warnings == 1 { "" } else { "s" }
        );
        if warnings > 0 {
            println!(
                "{}",
                "Warnings only; use --strict to fail on warnings.".dimmed()
            );
        }
        Ok(())
    } else {
        println!(
            "{} {} {}, {} error{}, {} warning{}.",
            "✗".red().bold(),
            infos.len(),
            package_noun(infos.len()),
            errors,
            if errors == 1 { "" } else { "s" },
            warnings,
            if warnings == 1 { "" } else { "s" }
        );
        anyhow::bail!(
            "{} lint problem(s)",
            errors + if strict { warnings } else { 0 }
        )
    }
}

fn signature(entry: &FileEntry) -> String {
    if entry.is_symlink {
        format!("symlink:{}", entry.symlink_target.as_deref().unwrap_or(""))
    } else {
        format!("file:{}", entry.hash)
    }
}

/// Older `cit build` output recorded directories as entries with no hash, no
/// symlink flag and no target. They are tolerated, not linted.
fn is_directory_record(entry: &FileEntry) -> bool {
    entry.hash.is_empty() && !entry.is_symlink && entry.symlink_target.is_none()
}

/// Generated at install time; multiple packages may ship a different copy.
fn is_volatile(rel: &str) -> bool {
    matches!(rel, "usr/share/info/dir" | "etc/ld.so.cache" | "etc/mtab")
        || rel.ends_with("/gconv-modules.cache")
        || rel.ends_with("/gschemas.compiled")
}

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

fn resolve_link(rel: &str, target: &str) -> Option<String> {
    let mut parts: Vec<String> = if target.starts_with('/') {
        Vec::new()
    } else {
        Path::new(rel)
            .parent()
            .map(|parent| {
                parent
                    .components()
                    .filter_map(|component| match component {
                        Component::Normal(part) => Some(part.to_string_lossy().to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    let stripped = target.trim_start_matches('/');
    for component in Path::new(stripped).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

fn exists_in(union: &BTreeMap<String, String>, rel: &str) -> bool {
    if rel.is_empty() {
        return true;
    }
    if union.contains_key(rel) {
        return true;
    }
    let prefix = format!("{}/", rel);
    union.keys().any(|key| key.starts_with(&prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileEntry;

    fn file(hash: &str) -> FileEntry {
        FileEntry {
            hash: hash.to_string(),
            mode: "0644".to_string(),
            size: 0,
            is_symlink: false,
            symlink_target: None,
        }
    }

    #[test]
    fn directory_records_are_ignored() {
        let empty = FileEntry {
            hash: String::new(),
            mode: "0644".to_string(),
            size: 0,
            is_symlink: false,
            symlink_target: None,
        };
        assert!(is_directory_record(&empty));
        assert!(!is_directory_record(&file("abc")));
    }

    #[test]
    fn relative_and_absolute_links_resolve() {
        assert_eq!(
            resolve_link("usr/bin/tool", "../lib/libx.so"),
            Some("usr/lib/libx.so".to_string())
        );
        assert_eq!(
            resolve_link("usr/bin/tool", "/usr/share/x"),
            Some("usr/share/x".to_string())
        );
        assert_eq!(resolve_link("tool", "../../escape"), None);
    }

    #[test]
    fn union_checks_files_and_directories() {
        let mut union = BTreeMap::new();
        union.insert("usr/lib/libx.so".to_string(), "file:1".to_string());
        assert!(exists_in(&union, "usr/lib/libx.so"));
        assert!(exists_in(&union, "usr/lib"));
        assert!(!exists_in(&union, "usr/bin/missing"));
    }
}
