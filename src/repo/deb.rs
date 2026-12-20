use crate::config::RepoConfig;
use crate::fetch;
use crate::repo::Package;
use flate2::read::GzDecoder;
use std::fs;
use std::io::{BufRead, BufReader};

pub fn load_deb_repo(
    repo: &RepoConfig,
    pb: Option<&indicatif::ProgressBar>,
) -> Result<Vec<Package>, String> {
    let suite = repo.suite.as_deref().unwrap_or("stable");
    let packages_url = format!(
        "{}/dists/{}/main/binary-{}/Packages.gz",
        repo.url,
        suite,
        crate::arch::debian()
    );
    let packages_path = format!(
        "/tmp/{}_Packages_{}.gz",
        repo.name.replace("/", "_"),
        std::process::id()
    );

    fetch::download_file_with_optional_bar(&packages_url, &packages_path, pb)?;

    if !std::path::Path::new(&packages_path).exists() {
        return Err("Packages.gz not found".to_string());
    }

    let file = fs::File::open(&packages_path).map_err(|e| e.to_string())?;
    let gz = GzDecoder::new(file);
    let reader = BufReader::new(gz);

    let mut packages = Vec::new();
    let mut current = empty_package(&repo.name);
    let mut in_pkg = false;
    let mut field: Option<String> = None;

    for line in reader.lines() {
        let line = line.map_err(|e| e.to_string())?;

        if line.is_empty() {
            if in_pkg && !current.name.is_empty() && !current.version.is_empty() {
                packages.push(current.clone());
            }
            current = empty_package(&repo.name);
            in_pkg = false;
            field = None;
            continue;
        }
        // Continuation lines belong to the previous field (long Depends etc.).
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(field) = field.as_deref() {
                apply_deb_field(&mut current, field, line.trim());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            field = None;
            continue;
        };
        let value = value.trim();
        field = Some(key.to_string());
        if key == "Package" {
            current.name = value.to_string();
            in_pkg = true;
        } else if key == "Version" {
            current.version = value.to_string();
        } else {
            apply_deb_field(&mut current, key, value);
        }
    }

    // The final stanza usually has no trailing blank line.
    if in_pkg && !current.name.is_empty() && !current.version.is_empty() {
        packages.push(current);
    }

    let _ = fs::remove_file(&packages_path);
    Ok(packages)
}

fn empty_package(repo: &str) -> Package {
    Package {
        name: String::new(),
        version: String::new(),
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

fn apply_deb_field(pkg: &mut Package, key: &str, value: &str) {
    match key {
        "Depends" | "Pre-Depends" => {
            for dep in value.split(',') {
                let dep = dep.trim();
                let dep_name = dep.split_whitespace().next().unwrap_or(dep);
                if !dep_name.is_empty() && !pkg.dependencies.iter().any(|d| d == dep_name) {
                    pkg.dependencies.push(dep_name.to_string());
                }
            }
        }
        "Provides" => {
            for dep in value.split(',') {
                let dep = dep.trim();
                let dep_name = dep.split_whitespace().next().unwrap_or(dep);
                let dep_name = dep_name.split('(').next().unwrap_or(dep_name).trim();
                if !dep_name.is_empty() && !pkg.provides.iter().any(|p| p == dep_name) {
                    pkg.provides.push(dep_name.to_string());
                }
            }
        }
        "Conflicts" | "Breaks" | "Replaces" => {
            for dep in value.split(',') {
                let dep = dep.trim();
                let dep_name = dep.split_whitespace().next().unwrap_or(dep);
                if !dep_name.is_empty() && !pkg.conflicts.iter().any(|c| c == dep_name) {
                    pkg.conflicts.push(dep_name.to_string());
                }
            }
        }
        "Filename" => {
            if !value.is_empty() {
                pkg.filename = Some(value.to_string());
            }
        }
        "Size" => {
            if let Ok(size) = value.parse::<u64>() {
                if size > 1024 * 1024 {
                    pkg.size = Some(format!("{:.2} MiB", size as f64 / 1024.0 / 1024.0));
                } else if size > 1024 {
                    pkg.size = Some(format!("{:.2} KiB", size as f64 / 1024.0));
                } else {
                    pkg.size = Some(format!("{} B", size));
                }
            }
        }
        "SHA256" => {
            if !value.is_empty() {
                pkg.sha256 = Some(value.to_string());
            }
        }
        "Section" if !value.is_empty() => {
            pkg.groups.push(value.to_string());
        }
        _ => {}
    }
}
