use crate::config::RepoConfig;
use crate::fetch;
use crate::repo::Package;
use flate2::read::GzDecoder;
use std::fs;
use std::io::Read;
use tar::Archive;

pub fn load_arch_repo(
    repo: &RepoConfig,
    pb: Option<&indicatif::ProgressBar>,
) -> Result<Vec<Package>, String> {
    let repo_name = repo.name.rsplit('/').next().unwrap_or(&repo.name);
    let url_base = repo.url.trim_end_matches('/');
    let last_segment = url_base.rsplit('/').next().unwrap_or("");
    // `cit-mk` passes the full index URL once it has probed the mirror; a
    // plain repository base URL gets the conventional `<repo>.db` appended.
    let (db_url, db_name) = if url_base.ends_with(".db") {
        (url_base.to_string(), last_segment.to_string())
    } else {
        let db_name = match repo_name {
            "core" => "core.db",
            "extra" => "extra.db",
            "multilib" => "multilib.db",
            _ => &format!("{}.db", repo_name),
        };
        (format!("{}/{}", url_base, db_name), db_name.to_string())
    };
    let db_path = format!(
        "/tmp/{}_{}.db",
        repo.name.replace("/", "_"),
        std::process::id()
    );

    match fetch::download_file_with_optional_bar(&db_url, &db_path, pb) {
        Ok(_) => {}
        Err(e) => {
            println!("  ⚠ Failed to download {}: {}", db_name, e);
            return Ok(Vec::new());
        }
    }

    let mut raw = match fs::read(&db_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            println!("  ⚠ Failed to open {}: {}", db_name, e);
            return Ok(Vec::new());
        }
    };
    let _ = fs::remove_file(&db_path);

    // Arch `.db` files are gzip; CachyOS and newer repositories ship zstd.
    let tar_bytes: Vec<u8> = if raw.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        match zstd::stream::decode_all(&raw[..]) {
            Ok(bytes) => bytes,
            Err(e) => {
                println!("  ⚠ Failed to decompress {}: {}", db_name, e);
                return Ok(Vec::new());
            }
        }
    } else {
        let mut out = Vec::new();
        if let Err(e) = GzDecoder::new(&raw[..]).read_to_end(&mut out) {
            println!("  ⚠ Failed to decompress {}: {}", db_name, e);
            return Ok(Vec::new());
        }
        out
    };
    raw.clear();

    let mut packages = Vec::new();
    let mut descs: std::collections::BTreeMap<String, Vec<u8>> = std::collections::BTreeMap::new();
    if let Ok(mut archive) = Archive::new(&tar_bytes[..]).entries() {
        while let Some(Ok(mut entry)) = archive.next() {
            let Ok(path) = entry.path() else { continue };
            let path = path.to_path_buf();
            if path.file_name().and_then(|n| n.to_str()) != Some("desc") {
                continue;
            }
            let Some(parent) = path.parent().and_then(|p| p.file_name()) else {
                continue;
            };
            let mut content = Vec::new();
            if entry.read_to_end(&mut content).is_ok() {
                descs.insert(parent.to_string_lossy().to_string(), content);
            }
        }
    }

    for (dir_name, bytes) in descs {
        let Ok(content) = String::from_utf8(bytes) else {
            continue;
        };

        let mut pkg_name_from_desc = String::new();
        let mut version = String::new();
        let mut pkg_size = None;
        let mut license = None;
        let mut dependencies = Vec::new();
        let mut provides = Vec::new();
        let mut conflicts = Vec::new();
        let mut filename = None;
        let mut sha256 = None;
        let mut groups = Vec::new();

        let mut lines = content.lines().peekable();
        while let Some(line) = lines.next() {
            if line == "%NAME%" {
                if let Some(n) = lines.next() {
                    pkg_name_from_desc = n.to_string();
                }
            } else if line == "%VERSION%" {
                if let Some(ver) = lines.next() {
                    version = ver.to_string();
                }
            } else if line == "%CSIZE%" {
                if let Some(size) = lines.next() {
                    if let Ok(size_num) = size.parse::<u64>() {
                        if size_num > 1024 * 1024 {
                            pkg_size =
                                Some(format!("{:.2} MiB", size_num as f64 / 1024.0 / 1024.0));
                        } else if size_num > 1024 {
                            pkg_size = Some(format!("{:.2} KiB", size_num as f64 / 1024.0));
                        } else {
                            pkg_size = Some(format!("{} B", size_num));
                        }
                    }
                }
            } else if line == "%LICENSE%" {
                if let Some(lic) = lines.next() {
                    license = Some(lic.to_string());
                }
            } else if line == "%FILENAME%" {
                if let Some(name) = lines.next() {
                    if !name.trim().is_empty() {
                        filename = Some(name.trim().to_string());
                    }
                }
            } else if line == "%SHA256SUM%" {
                if let Some(sum) = lines.next() {
                    sha256 = Some(sum.trim().to_string());
                }
            } else if line == "%DEPENDS%" {
                while let Some(dep) = lines.peek() {
                    if dep.starts_with('%') {
                        break;
                    }
                    let dep = lines.next().unwrap_or_default();
                    if !dep.is_empty() {
                        let dep_name = dep.split_whitespace().next().unwrap_or(dep);
                        dependencies.push(dep_name.to_string());
                    }
                }
            } else if line == "%PROVIDES%" {
                while let Some(prov) = lines.peek() {
                    if prov.starts_with('%') {
                        break;
                    }
                    let prov = lines.next().unwrap_or_default();
                    if !prov.is_empty() {
                        let prov_name = prov.split_whitespace().next().unwrap_or(prov);
                        provides.push(prov_name.to_string());
                    }
                }
            } else if line == "%CONFLICTS%" {
                while let Some(conflict) = lines.peek() {
                    if conflict.starts_with('%') {
                        break;
                    }
                    let conflict = lines.next().unwrap_or_default();
                    if !conflict.is_empty() {
                        let conflict_name = conflict.split_whitespace().next().unwrap_or(conflict);
                        conflicts.push(conflict_name.to_string());
                    }
                }
            } else if line == "%GROUPS%" {
                while let Some(group) = lines.peek() {
                    if group.starts_with('%') {
                        break;
                    }
                    let group = lines.next().unwrap_or_default();
                    if !group.is_empty() {
                        groups.push(group.trim().to_string());
                    }
                }
            }
        }

        let pkg_name_clean = if !pkg_name_from_desc.is_empty() {
            pkg_name_from_desc
        } else {
            dir_name
                .rsplitn(3, '-')
                .nth(2)
                .unwrap_or(&dir_name)
                .to_string()
        };

        if !pkg_name_clean.is_empty() && !version.is_empty() {
            packages.push(Package {
                name: pkg_name_clean,
                version,
                repo: repo.name.clone(),
                size: pkg_size,
                license,
                dependencies,
                provides,
                filename,
                sha256,
                groups,
                conflicts,
            });
        }
    }

    Ok(packages)
}
