use super::manifest::Citpkg;
use colored::*;
use std::fs;
use std::path::Path;

pub fn build_from_dir(dir: &str, output: &str) -> Result<(), String> {
    build_package(dir, Some(output), None)
}

/// Build a `.citpkg` from `dir`.
///
/// `output` defaults to `<name>-<version>.citpkg` in the current directory.
/// `manifest` overrides the `CITPKG` file inside `dir`.
pub fn build_package(
    dir: &str,
    output: Option<&str>,
    manifest: Option<&str>,
) -> Result<(), String> {
    let dir_path = Path::new(dir);
    if !dir_path.exists() {
        return Err(format!("dir not found: {}", dir));
    }

    let manifest_path = match manifest {
        Some(path) => Path::new(path).to_path_buf(),
        None => dir_path.join("CITPKG"),
    };
    if !manifest_path.exists() {
        return Err(format!("CITPKG not found: {}", manifest_path.display()));
    }

    let mut manifest = Citpkg::load(&manifest_path.to_string_lossy())?;

    let data_dir = dir_path.join("data");
    if data_dir.exists() {
        scan_data(&data_dir, &data_dir, &mut manifest)?;
    }

    let output = output.map(|o| o.to_string()).unwrap_or_else(|| {
        format!(
            "{}-{}.citpkg",
            manifest.package.name, manifest.package.version
        )
    });

    let tmp_manifest = dir_path.join("CITPKG.tmp");
    manifest.save(&tmp_manifest.to_string_lossy())?;

    let output_path = Path::new(&output);
    let file = fs::File::create(output_path).map_err(|e| e.to_string())?;
    let zstd = zstd::Encoder::new(file, 9).map_err(|e| e.to_string())?;
    let mut tar = tar::Builder::new(zstd);

    tar.append_path_with_name(&tmp_manifest, "CITPKG")
        .map_err(|e| e.to_string())?;

    if data_dir.exists() {
        tar.append_dir_all("data", &data_dir)
            .map_err(|e| e.to_string())?;
    }

    for sub in ["hooks", "services", "mtree"] {
        let p = dir_path.join(sub);
        if p.exists() {
            tar.append_dir_all(sub, &p).map_err(|e| e.to_string())?;
        }
    }

    tar.finish().map_err(|e| e.to_string())?;
    let zstd = tar.into_inner().map_err(|e| e.to_string())?;
    zstd.finish().map_err(|e| e.to_string())?;

    let _ = fs::remove_file(&tmp_manifest);

    println!("{} built {}", "✓".green(), output.cyan());
    Ok(())
}

fn scan_data(base: &Path, current: &Path, manifest: &mut Citpkg) -> Result<(), String> {
    for entry in fs::read_dir(current).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = entry.metadata().map_err(|e| e.to_string())?;

        if meta.is_dir() {
            scan_data(base, &path, manifest)?;
        } else {
            let rel = path.strip_prefix(base).map_err(|e| e.to_string())?;
            let rel_str = rel.to_string_lossy().to_string();

            let hash = crate::registry::Registry::hash_file(&path)
                .unwrap_or_else(|_| "sha256:?".to_string());

            use std::os::unix::fs::PermissionsExt;
            let mode = format!("{:04o}", meta.permissions().mode() & 0o7777);

            manifest
                .files
                .insert(rel_str, super::manifest::FileEntry { hash, mode });
        }
    }
    Ok(())
}

pub fn init_template(name: &str) -> Result<(), String> {
    let dir = Path::new(name);
    if dir.exists() {
        return Err(format!("dir already exists: {}", name));
    }

    fs::create_dir_all(dir.join("data")).map_err(|e| e.to_string())?;
    fs::create_dir_all(dir.join("hooks")).map_err(|e| e.to_string())?;
    fs::create_dir_all(dir.join("services")).map_err(|e| e.to_string())?;

    let manifest = format!(
        r#"[package]
name = "{name}"
version = "1.0.0"
release = "1"
arch = "{arch}"
license = "MIT"
description = "My package"
homepage = ""
maintainer = "you <you@example.com>"

[dependencies]
runtime = []

[namespaces]
mnt = false
pid = false
net = false

[cgroups]
memory = "128M"

[files]
"#,
        name = name,
        arch = crate::arch::canonical()
    );

    fs::write(dir.join("CITPKG"), manifest).map_err(|e| e.to_string())?;
    fs::write(
        dir.join("README.md"),
        format!("# {}\n\nMy citpkg package.\n", name),
    )
    .map_err(|e| e.to_string())?;

    // A commented example so package authors discover the hook interface.
    fs::write(
        dir.join("hooks/post-install.sh"),
        "#!/bin/sh\n\
         # Runs after the package is fully installed.\n\
         # Other phases: pre-install, pre-upgrade, post-upgrade,\n\
         #                pre-remove, post-remove (one file per phase).\n\
         #\n\
         # Environment provided by CIT:\n\
         #   CIT_PKG_NAME CIT_PKG_VERSION CIT_PKG_REPO\n\
         #   CIT_INSTALL_DIR CIT_ROOT CIT_USER CIT_HOOK_PHASE\n\
         #   CIT_OLD_VERSION (upgrades only)\n\
         echo \"$CIT_PKG_NAME installed to $CIT_INSTALL_DIR\"\n",
    )
    .map_err(|e| e.to_string())?;

    println!("{} created {}", "✓".green(), name.cyan());
    println!("  → edit {}/CITPKG", name);
    println!("  → add files to {}/data/", name);
    println!("  → cit build --dir {}", name);

    Ok(())
}
