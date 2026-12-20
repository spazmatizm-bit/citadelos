use crate::registry::{PackageEntry, Registry};
use colored::*;
use std::fs;
use std::path::Path;

pub fn install_local_citpkg(pkg_path: &str, noconfirm: bool) -> Result<(), String> {
    println!();
    println!(
        "{}",
        format!(":: Loading local package: {}", pkg_path).bold()
    );

    let manifest = crate::citpkg::extract::read_citpkg_manifest(pkg_path)?;

    if !crate::citadel::is_root() {
        crate::citadel::escalate(&[])?;
    }

    println!();
    println!("  Name:        {}", manifest.package.name.cyan());
    println!(
        "  Version:     {}",
        format!("{}-{}", manifest.package.version, manifest.package.release).green()
    );
    println!("  Arch:        {}", manifest.package.arch);
    println!("  License:     {}", manifest.package.license);
    println!("  Description: {}", manifest.package.description);
    println!("  Source:      {}", manifest.package.source);
    println!("  Mode:        {}", "host filesystem (/)".cyan());
    if !manifest.dependencies.runtime.is_empty() {
        println!(
            "  Deps:        {}",
            manifest.dependencies.runtime.join(", ")
        );
    }
    if !manifest.files.is_empty() {
        println!("  Files:       {}", manifest.files.len());
    }

    // Проверяем зависимости
    if !manifest.dependencies.runtime.is_empty() {
        println!();
        println!("{}", ":: Checking dependencies...".bold());

        let reg = Registry::open();
        let installed = reg.read_packages();
        let installed_names: std::collections::HashSet<String> =
            installed.iter().map(|p| p.name.clone()).collect();

        let mut missing = Vec::new();
        for dep in &manifest.dependencies.runtime {
            if dep.contains(".so")
                || dep.contains("(")
                || dep.contains(")")
                || dep.contains(">=")
                || dep.contains("<=")
                || dep.contains('=')
                || dep.ends_with("-completion")
                || dep.ends_with("-devel")
            {
                continue;
            }
            if installed_names.contains(dep) {
                println!("  {} {} already installed", "✓".green(), dep.cyan());
            } else {
                println!("  {} {} not installed", "✗".red(), dep.cyan());
                missing.push(dep.clone());
            }
        }

        if !missing.is_empty() {
            println!();
            println!(
                "{}",
                format!(":: {} missing dependencies", missing.len())
                    .yellow()
                    .bold()
            );
            for m in &missing {
                println!("  → cit install {}", m.cyan());
            }
            if noconfirm {
                println!(
                    "{}",
                    "   Continuing without installing missing dependencies.".yellow()
                );
            } else {
                println!("{}", "   Continue anyway? [y/N]".yellow());
                print!("   > ");
                use std::io::Write;
                std::io::stdout().flush().unwrap();
                let mut input = String::new();
                std::io::stdin().read_line(&mut input).unwrap();
                if input.trim().to_lowercase() != "y" {
                    println!("{}", "Cancelled.".yellow());
                    return Ok(());
                }
            }
        }
    }

    if !noconfirm {
        println!();
        print!("Proceed with install? [Y/n] ");
        use std::io::Write;
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        let ans = input.trim().to_lowercase();
        if ans == "n" || ans == "no" {
            println!("{}", "Cancelled.".yellow());
            return Ok(());
        }
    }

    // Merge the .citpkg into the live host filesystem.
    let root = crate::install::alt::host_root();

    let reg = Registry::open();
    if let Some(existing) = reg.latest_packages().get(&manifest.package.name) {
        if existing.alt && existing.path == "/" {
            println!(
                "{}",
                format!("Already installed at {}", existing.path).yellow()
            );
            return Ok(());
        }
        if existing.alt {
            return Err(format!(
                "package '{}' is already installed at the legacy location {}. \
                 Remove it first: cit remove {}",
                manifest.package.name, existing.path, manifest.package.name
            ));
        }
        return Err(format!(
            "package '{}' is already installed as a legacy tier package (t{}). \
             Remove it first: cit remove {}",
            manifest.package.name, existing.tier, manifest.package.name
        ));
    }

    let full_version = format!("{}-{}", manifest.package.version, manifest.package.release);
    let discovered = crate::hooks::discover_citpkg(Path::new(pkg_path));
    let ctx =
        crate::hooks::HookContext::new(&manifest.package.name, &full_version, "local", 0, &root)
            .alt(true);

    if let Err(e) = crate::hooks::run_phase("pre-install", &discovered, &ctx) {
        return Err(format!("pre-install hook failed: {}", e));
    }

    let meta = crate::install::alt::meta_dir(&manifest.package.name);
    fs::create_dir_all(&meta).map_err(|e| e.to_string())?;

    let staging = crate::citadel::cache_dir().join(".staging").join(format!(
        "{}-{}-host.citpkg",
        manifest.package.name,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    if let Err(e) = crate::citpkg::extract::extract_citpkg(pkg_path, &staging.to_string_lossy()) {
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }

    let merged = match crate::install::alt::merge(
        &staging,
        &root,
        &manifest.package.name,
        &full_version,
        "local",
        &[],
    ) {
        Ok(count) => count,
        Err(e) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    let _ = fs::remove_dir_all(&staging);

    let _ = crate::hooks::store(&meta, &discovered);
    crate::pkgmeta::write_dependencies(&meta, &manifest.dependencies.runtime);
    let root_str = root.to_string_lossy().to_string();
    let _ = reg.record_package(PackageEntry {
        name: manifest.package.name.clone(),
        version: full_version.clone(),
        repo: "local".to_string(),
        tier: 0,
        path: root_str.clone(),
        installed_at: 0,
        reason: "explicit".to_string(),
        alt: true,
    });
    let _ = reg.journal(
        "install",
        &manifest.package.name,
        &full_version,
        "local",
        0,
        &root_str,
    );

    if let Err(e) = crate::hooks::run_phase("post-install", &discovered, &ctx) {
        eprintln!(
            "  \u{26a0} post-install hook for {} failed: {}",
            manifest.package.name, e
        );
        let _ = reg.journal(
            "hook-failed",
            &manifest.package.name,
            &full_version,
            "local",
            0,
            &root_str,
        );
    }

    println!();
    println!(
        "{} {} merged {} file(s) into {}",
        "✓".green().bold(),
        manifest.package.name,
        merged,
        root.display()
    );
    Ok(())
}
