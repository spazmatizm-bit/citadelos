//! Resumable, verified, parallel package downloads for citstrap v2.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::repo::Package;

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub cache: PathBuf,
    pub offline: bool,
    pub jobs: usize,
    pub mirrors: Vec<String>,
    pub retries: usize,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            cache: PathBuf::from("/var/cache/citstrap"),
            offline: false,
            jobs: 4,
            mirrors: Vec::new(),
            retries: 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadError {
    pub package: String,
    pub message: String,
}

fn normalized_sha256(package: &Package) -> Option<String> {
    package
        .sha256
        .as_deref()
        .map(|s| s.trim_start_matches("sha256:").to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("{}: {}", path.display(), e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn verify(path: &Path, package: &Package) -> Result<(), String> {
    let Some(expected) = normalized_sha256(package) else {
        return Ok(());
    };
    let actual = sha256_file(path)?;
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "checksum mismatch for {} (expected {}, got {})",
            package.name, expected, actual
        ))
    }
}

fn filename(package: &Package) -> String {
    package.filename.clone().unwrap_or_else(|| {
        format!(
            "{}-{}-{}.pkg.tar.zst",
            package.name,
            package.version,
            crate::arch::arch()
        )
    })
}

fn candidates(
    package: &Package,
    repos: &BTreeMap<String, String>,
    options: &DownloadOptions,
) -> Vec<String> {
    let file = filename(package);
    let mut urls = Vec::new();
    if let Some(base) = repos.get(&package.repo) {
        urls.push(format!("{}/{}", base.trim_end_matches('/'), file));
    }
    for mirror in &options.mirrors {
        let url = format!("{}/{}", mirror.trim_end_matches('/'), file);
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

fn download_from(url: &str, destination: &Path) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("http client: {e}"))?;

    let part = destination.with_extension(format!(
        "{}.part",
        destination
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("download")
    ));
    let existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);

    let mut request = client.get(url);
    if existing > 0 {
        request = request.header("Range", format!("bytes={existing}-"));
    }
    let mut response = request.send().map_err(|e| format!("{url}: {e}"))?;

    // A complete `.part` file makes Range requests unsatisfiable. Treat that
    // as "already downloaded" so a crash between the last byte and the rename
    // can be resumed; verification below catches a truncated or corrupt file.
    if existing > 0 && response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        drop(response);
        fs::rename(&part, destination).map_err(|e| {
            format!(
                "cannot move {} to {}: {}",
                part.display(),
                destination.display(),
                e
            )
        })?;
        return Ok(());
    }
    if !response.status().is_success() {
        return Err(format!("{url}: HTTP {}", response.status()));
    }

    // If the server ignored Range, restart from zero.
    if existing > 0 && response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        let _ = fs::remove_file(&part);
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&part)
        .map_err(|e| format!("{}: {}", part.display(), e))?;

    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|e| format!("{url}: {e}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|e| format!("{}: {}", part.display(), e))?;
    }
    file.flush()
        .map_err(|e| format!("{}: {}", part.display(), e))?;
    drop(file);

    fs::rename(&part, destination).map_err(|e| {
        format!(
            "cannot move {} to {}: {}",
            part.display(),
            destination.display(),
            e
        )
    })?;
    Ok(())
}

fn fetch_one(
    package: &Package,
    repos: &BTreeMap<String, String>,
    options: &DownloadOptions,
) -> Result<PathBuf, String> {
    let path = options.cache.join(filename(package));
    if path.is_file() {
        if verify(&path, package).is_ok() {
            return Ok(path);
        }
        let _ = fs::remove_file(&path);
    }
    if options.offline {
        return Err(format!(
            "{} is not in the offline cache at {}",
            package.name,
            options.cache.display()
        ));
    }
    let urls = candidates(package, repos, options);
    if urls.is_empty() {
        return Err(format!("no repository URL for {}", package.repo));
    }

    let mut last_error = String::new();
    for url in &urls {
        for attempt in 0..=options.retries {
            match download_from(url, &path) {
                Ok(()) => match verify(&path, package) {
                    Ok(()) => return Ok(path),
                    Err(error) => {
                        last_error = error;
                        let _ = fs::remove_file(&path);
                    }
                },
                Err(error) => {
                    last_error = error;
                    if attempt < options.retries {
                        std::thread::sleep(Duration::from_millis(500 * (attempt as u64 + 1)));
                    }
                }
            }
        }
    }
    Err(if last_error.is_empty() {
        format!("could not download {}", package.name)
    } else {
        last_error
    })
}

/// Download (or reuse) every package. Returns paths in the same order.
pub fn fetch_all(
    packages: &[Package],
    repos: &BTreeMap<String, String>,
    options: &DownloadOptions,
) -> Result<Vec<(Package, PathBuf)>, Vec<DownloadError>> {
    fs::create_dir_all(&options.cache).ok();

    let progress = ProgressBar::new(packages.len() as u64);
    progress.set_style(
        ProgressStyle::with_template(
            "  {spinner} [{elapsed_precise}] [{bar:32}] {pos}/{len} {msg}",
        )
        .unwrap()
        .progress_chars("=>-"),
    );

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(options.jobs.max(1))
        .build()
        .map_err(|e| {
            vec![DownloadError {
                package: "downloads".to_string(),
                message: format!("cannot start download pool: {e}"),
            }]
        })?;

    let results: Vec<Result<(Package, PathBuf), DownloadError>> = pool.install(|| {
        packages
            .par_iter()
            .map(|package| {
                progress.set_message(format!("{}-{}", package.name, package.version));
                let result = fetch_one(package, repos, options).map(|path| (package.clone(), path));
                progress.inc(1);
                match result {
                    Ok(value) => Ok(value),
                    Err(message) => Err(DownloadError {
                        package: package.name.clone(),
                        message,
                    }),
                }
            })
            .collect()
    });

    progress.finish_and_clear();
    let mut successes = Vec::new();
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(value) => successes.push(value),
            Err(error) => errors.push(error),
        }
    }
    if errors.is_empty() {
        Ok(successes)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(name: &str, sha: Option<&str>) -> Package {
        Package {
            name: name.to_string(),
            version: "1.0-1".to_string(),
            repo: "artix/world".to_string(),
            filename: Some(format!("{name}-1.0-1-x86_64.pkg.tar.zst")),
            sha256: sha.map(str::to_string),
            size: None,
            dependencies: Vec::new(),
            provides: Vec::new(),
            groups: Vec::new(),
            conflicts: Vec::new(),
            license: None,
        }
    }

    #[test]
    fn offline_install_uses_a_verified_cached_archive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo-1.0-1-x86_64.pkg.tar.zst");
        fs::write(&path, b"hello").unwrap();
        let digest = hex(Sha256::digest(b"hello").as_slice());
        let package = package("demo", Some(&digest));
        let options = DownloadOptions {
            cache: dir.path().to_path_buf(),
            offline: true,
            ..DownloadOptions::default()
        };
        let result = fetch_one(&package, &BTreeMap::new(), &options).unwrap();
        assert_eq!(result, path);
    }

    #[test]
    fn offline_install_refuses_a_missing_or_corrupt_archive() {
        let dir = tempfile::tempdir().unwrap();
        let missing = package("demo", None);
        let options = DownloadOptions {
            cache: dir.path().to_path_buf(),
            offline: true,
            ..DownloadOptions::default()
        };
        assert!(fetch_one(&missing, &BTreeMap::new(), &options).is_err());

        let path = dir.path().join("demo-1.0-1-x86_64.pkg.tar.zst");
        fs::write(&path, b"hello").unwrap();
        let corrupt = package("demo", Some(&"00".repeat(32)));
        assert!(fetch_one(&corrupt, &BTreeMap::new(), &options).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn candidates_include_the_repo_and_mirrors() {
        let package = package("demo", None);
        let mut repos = BTreeMap::new();
        repos.insert("artix/world".to_string(), "https://repo".to_string());
        let options = DownloadOptions {
            mirrors: vec!["https://mirror".to_string()],
            ..DownloadOptions::default()
        };
        let urls = candidates(&package, &repos, &options);
        assert!(urls[0].starts_with("https://repo/"));
        assert!(urls.iter().any(|u| u.starts_with("https://mirror/")));
    }
}
