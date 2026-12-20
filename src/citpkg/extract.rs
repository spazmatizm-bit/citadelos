use std::fs;
use std::path::{Path, PathBuf};

/// Extract the `data/` subtree of a `.citpkg` into `dest`.
///
/// Archive paths and symlink targets are validated so a package cannot write
/// outside of `dest`.
pub fn extract_citpkg(pkg_path: &str, dest: &str) -> Result<(), String> {
    let file = fs::File::open(pkg_path).map_err(|e| format!("open: {}", e))?;
    let zstd = zstd::Decoder::new(file).map_err(|e| format!("zstd: {}", e))?;
    let mut archive = tar::Archive::new(zstd);

    let base = Path::new(dest);
    fs::create_dir_all(base).map_err(|e| e.to_string())?;

    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.to_path_buf();

        let rel = match path.strip_prefix("data/") {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => continue,
        };
        if rel.as_os_str().is_empty() {
            continue;
        }

        let target = crate::citadel::safe_join(base, &rel)?;

        // A symlink may point to a sibling inside the package (e.g. ../lib/libx.so),
        // but never outside of the installation directory.
        if entry.header().entry_type().is_symlink() || entry.header().entry_type().is_hard_link() {
            let link = entry.link_name().map_err(|e| e.to_string())?;
            if let Some(link) = link {
                let resolved = match target.parent() {
                    Some(parent) => parent.join(link.as_ref()),
                    None => PathBuf::from(link.as_ref()),
                };
                if !crate::citadel::path_within(base, &resolved) {
                    return Err(format!(
                        "unsafe symlink in package: {} -> {}",
                        rel.display(),
                        link.display()
                    ));
                }
            }
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        entry.unpack(&target).map_err(|e| e.to_string())?;
    }

    Ok(())
}

pub fn read_citpkg_manifest(pkg_path: &str) -> Result<crate::citpkg::manifest::Citpkg, String> {
    let file = fs::File::open(pkg_path).map_err(|e| format!("open: {}", e))?;
    let zstd = zstd::Decoder::new(file).map_err(|e| format!("zstd: {}", e))?;
    let mut archive = tar::Archive::new(zstd);

    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?;
        if path == Path::new("CITPKG") {
            let mut content = String::new();
            use std::io::Read;
            entry
                .read_to_string(&mut content)
                .map_err(|e| e.to_string())?;
            return toml::from_str(&content).map_err(|e| format!("CITPKG parse: {}", e));
        }
    }

    Err("CITPKG not found in archive".to_string())
}
