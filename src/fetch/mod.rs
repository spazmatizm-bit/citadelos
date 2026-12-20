use indicatif::ProgressBar;
use reqwest::blocking::Client;
use std::fs;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static PART_COUNTER: AtomicU64 = AtomicU64::new(0);

fn client() -> Result<Client, String> {
    Client::builder()
        // Connect quickly, but allow large packages to take as long as they need.
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(3600))
        .build()
        .map_err(|e| e.to_string())
}

/// Fetch a small text document (metadata, an ebuild, an eclass, …).
pub fn get_string(url: &str) -> Result<String, String> {
    let client = client()?;
    let response = client
        .get(url)
        .header(
            "User-Agent",
            "cit/0.1 (+https://github.com/spazmatizm-bit/cit)",
        )
        .send()
        .map_err(|e| format!("{}: {}", url, e))?;
    if !response.status().is_success() {
        return Err(format!("{}: HTTP {}", url, response.status()));
    }
    response.text().map_err(|e| format!("{}: {}", url, e))
}

/// A temporary sibling path so a failed/interrupted download never looks complete.
fn part_path(path: &str) -> std::path::PathBuf {
    let n = PART_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::path::PathBuf::from(format!("{}.{}.{}.part", path, std::process::id(), n))
}

fn download_to(
    url: &str,
    path: &str,
    pb: Option<&ProgressBar>,
    total: Option<Arc<Mutex<ProgressBar>>>,
) -> Result<(), String> {
    let client = client()?;
    let mut response = client.get(url).send().map_err(|e| e.to_string())?;

    if !response.status().is_success() {
        return Err(format!("HTTP error: {}", response.status()));
    }

    let expected = response.content_length();
    if let (Some(bar), Some(len)) = (pb, expected) {
        bar.set_length(len);
    }

    if let Some(parent) = std::path::Path::new(path).parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let tmp = part_path(path);
    let result = (|| -> Result<(), String> {
        let mut file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut buf = [0u8; 64 * 1024];
        let mut written: u64 = 0;

        loop {
            let n = response.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            written += n as u64;

            if let Some(bar) = pb {
                bar.set_position(written);
                bar.tick();
            }
            if let Some(ref total) = total {
                if let Ok(guard) = total.lock() {
                    let cur = guard.position();
                    guard.set_position(cur.saturating_add(n as u64));
                    guard.tick();
                }
            }
        }

        file.flush().map_err(|e| e.to_string())?;

        if let Some(expected) = expected {
            if written != expected {
                return Err(format!(
                    "truncated download: got {} of {} bytes",
                    written, expected
                ));
            }
        }

        fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn download_file(url: &str, path: &str, _label: &str) -> Result<(), String> {
    download_to(url, path, None, None)
}

pub fn download_file_with_bar(
    url: &str,
    path: &str,
    pb: &ProgressBar,
    total: Option<Arc<Mutex<ProgressBar>>>,
) -> Result<(), String> {
    download_to(url, path, Some(pb), total)
}

pub fn download_file_with_optional_bar(
    url: &str,
    path: &str,
    pb: Option<&ProgressBar>,
) -> Result<(), String> {
    download_to(url, path, pb, None)
}
