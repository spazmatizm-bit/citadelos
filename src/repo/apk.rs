use crate::config::RepoConfig;
use crate::fetch;
use crate::repo::Package;
use flate2::read::MultiGzDecoder;
use std::fs;
use std::io::Read;
use tar::Archive;

pub fn load_apk_repo(
    repo: &RepoConfig,
    pb: Option<&indicatif::ProgressBar>,
) -> Result<Vec<Package>, String> {
    let index_url = format!("{}/APKINDEX.tar.gz", repo.url);
    let index_path = format!(
        "/tmp/{}_APKINDEX_{}.tar.gz",
        repo.name.replace("/", "_"),
        std::process::id()
    );

    fetch::download_file_with_optional_bar(&index_url, &index_path, pb)?;

    let file = fs::File::open(&index_path).map_err(|e| e.to_string())?;
    // Alpine signs indexes by prepending a gzip member, so the APKINDEX lives
    // in a later member. A plain GzDecoder stops after the first one.
    let gz = MultiGzDecoder::new(file);
    let mut archive = Archive::new(gz);

    let mut index_text = String::new();
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.to_path_buf();
        if path.to_string_lossy() == "APKINDEX" {
            entry
                .read_to_string(&mut index_text)
                .map_err(|e| e.to_string())?;
            break;
        }
    }

    let _ = fs::remove_file(&index_path);

    if index_text.is_empty() {
        return Err("APKINDEX not found inside tarball".to_string());
    }

    Ok(parse_apkindex(&index_text, &repo.name))
}

fn empty_package(repo_name: &str) -> Package {
    Package {
        name: String::new(),
        version: String::new(),
        repo: repo_name.to_string(),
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

fn parse_apkindex(content: &str, repo_name: &str) -> Vec<Package> {
    let mut packages = Vec::new();
    let mut cur = empty_package(repo_name);
    let mut sha256: Option<String> = None;
    let mut commit: Option<String> = None;

    for line in content.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            if !cur.name.is_empty() && !cur.version.is_empty() {
                cur.sha256 = sha256.clone().or_else(|| commit.clone());
                packages.push(cur.clone());
            }
            cur = empty_package(repo_name);
            sha256 = None;
            commit = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("P:") {
            cur.name = rest.to_string();
        } else if let Some(rest) = line.strip_prefix("V:") {
            cur.version = rest.to_string();
        } else if let Some(rest) = line.strip_prefix("S:") {
            if let Ok(size) = rest.parse::<u64>() {
                cur.size = Some(format_size(size));
            }
        } else if let Some(rest) = line.strip_prefix("L:") {
            cur.license = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("T:") {
            let _ = rest;
        } else if let Some(rest) = line.strip_prefix("C:") {
            if !rest.is_empty() {
                sha256 = Some(format!("Q1{}", rest));
            }
        } else if let Some(rest) = line.strip_prefix("c:") {
            if !rest.is_empty() {
                commit = Some(rest.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("D:") {
            for dep in rest.split_whitespace() {
                let Some(name) = apk_dep_name(dep) else {
                    continue;
                };
                if !cur.dependencies.iter().any(|d| d == &name) {
                    cur.dependencies.push(name);
                }
            }
        } else if let Some(rest) = line.strip_prefix("p:") {
            for prov in rest.split_whitespace() {
                let Some(name) = apk_provide_name(prov) else {
                    continue;
                };
                if !cur.provides.iter().any(|p| p == &name) {
                    cur.provides.push(name);
                }
            }
        }
    }

    if !cur.name.is_empty() && !cur.version.is_empty() {
        cur.sha256 = sha256.or(commit);
        packages.push(cur);
    }
    packages
}

/// Package name from an APKINDEX dependency token. `so:`/`cmd:`/`pc:` style
/// virtual dependencies are not package names and are skipped.
fn apk_dep_name(token: &str) -> Option<String> {
    if token.is_empty() || token.starts_with('!') || token.starts_with('/') {
        return None;
    }
    if token.contains(':') {
        return None;
    }
    let name = token.split(['>', '<', '=', '~']).next().unwrap_or(token);
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// Plain-name provides only; `cmd:foo`, `so:libx.so.1` and `pc:bar` are not
/// package names.
fn apk_provide_name(token: &str) -> Option<String> {
    if token.is_empty() || token.contains(':') || token.starts_with('/') {
        return None;
    }
    let name = token.split('=').next().unwrap_or(token);
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / 1024.0 / 1024.0 / 1024.0)
    } else if bytes >= 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / 1024.0 / 1024.0)
    } else if bytes >= 1024 {
        format!("{:.2} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}
