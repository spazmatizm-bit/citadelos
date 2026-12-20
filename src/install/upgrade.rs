use crate::repo::{find_package_in_repo, Package};
use colored::*;
use std::cmp::Ordering;
use std::io::Write;
use std::path::Path;

fn version_cmp(a: &str, b: &str) -> Ordering {
    // Debian-style epochs: "2:1.0" beats "1:9.0".
    let (ea, a) = split_epoch(a);
    let (eb, b) = split_epoch(b);
    if ea != eb {
        return ea.cmp(&eb);
    }

    let sep = |c: char| c == '.' || c == '-' || c == '+' || c == '_' || c == '~';
    let pa: Vec<&str> = a.split(sep).collect();
    let pb: Vec<&str> = b.split(sep).collect();

    for i in 0..pa.len().max(pb.len()) {
        let xa = pa.get(i).copied().unwrap_or("0");
        let xb = pb.get(i).copied().unwrap_or("0");

        let na = xa.parse::<u64>();
        let nb = xb.parse::<u64>();

        match (na, nb) {
            (Ok(na), Ok(nb)) => {
                if na != nb {
                    return na.cmp(&nb);
                }
            }
            _ => match xa.cmp(xb) {
                Ordering::Equal => continue,
                other => return other,
            },
        }
    }
    Ordering::Equal
}

fn split_epoch(version: &str) -> (u64, &str) {
    match version.split_once(':') {
        Some((epoch, rest)) => match epoch.parse::<u64>() {
            Ok(epoch) => (epoch, rest),
            Err(_) => (0, version),
        },
        None => (0, version),
    }
}

fn do_upgrade(pkg_name: &str, new_pkg: &Package) -> Result<(), String> {
    use crate::install::installer::Installer;

    let _ = pkg_name;

    let reg = crate::registry::Registry::open();
    let old_entry = reg.latest_packages().get(&new_pkg.name).cloned();
    let reason = old_entry
        .as_ref()
        .map(|p| p.reason.clone())
        .filter(|r| r != "removed")
        .unwrap_or_else(|| "explicit".to_string());

    // The host installer handles previous-file backup, removal, hooks and
    // rollback. It sees the existing registry entry and treats the install as
    // an upgrade.
    Installer::new().install_package_host(new_pkg, None, None, &reason, None)
}

pub fn upgrade_package(pkgname: &str, noconfirm: bool) {
    let all = super::remove::find_installed();
    let found: Vec<_> = all
        .iter()
        .filter(|p| p.name == pkgname && p.alt && p.path == Path::new("/"))
        .collect();

    if found.is_empty() {
        if all.iter().any(|p| p.name == pkgname) {
            eprintln!(
                "{} package '{}' is installed in a legacy location; remove and reinstall it to upgrade on the host",
                "error:".red().bold(),
                pkgname
            );
        } else {
            eprintln!(
                "{} package '{}' is not installed",
                "error:".red().bold(),
                pkgname
            );
        }
        return;
    }

    let target = found[0];
    let repo = target.repo.clone();
    let current_version = target.version.clone();

    let _ = crate::repo::find_package_in_repo("__nonexistent__", "__nonexistent__");

    let new_pkg = match find_package_in_repo(pkgname, &repo) {
        Some(p) => p,
        None => {
            println!();
            println!(
                "{} {} {} ({})",
                "::".blue().bold(),
                pkgname.cyan(),
                current_version.green(),
                repo.yellow()
            );
            println!("   {} No package found in {}", "ℹ".dimmed(), repo);
            return;
        }
    };

    let cmp = version_cmp(&new_pkg.version, &current_version);

    println!();
    println!(
        "{} {} ({})",
        "::".blue().bold(),
        pkgname.cyan(),
        repo.yellow()
    );

    if cmp != Ordering::Greater {
        println!(
            "   {} {} {}",
            "✓".green().bold(),
            current_version.green(),
            "(up to date)".dimmed()
        );
        return;
    }

    if !crate::citadel::is_root() {
        if let Err(e) = crate::citadel::escalate(&[]) {
            eprintln!("{} {}", "error:".red().bold(), e);
            return;
        }
    }

    println!(
        "   {}  →  {}",
        current_version.red(),
        new_pkg.version.green()
    );

    if !noconfirm {
        println!();
        print!("Proceed with upgrade? [Y/n] ");
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        let ans = input.trim().to_lowercase();
        if ans == "n" || ans == "no" {
            println!("{}", "Cancelled.".yellow());
            return;
        }
    }

    println!();
    print!(
        " {} {} → {} ... ",
        pkgname.cyan(),
        current_version.red(),
        new_pkg.version.green()
    );
    std::io::stdout().flush().unwrap();

    if let Err(e) = do_upgrade(pkgname, &new_pkg) {
        println!("{}", format!("failed: {}", e).red());
        return;
    }

    println!("{}", "done".green());
}

pub fn update_all_packages(noconfirm: bool) {
    let packages: Vec<_> = super::remove::find_installed()
        .into_iter()
        .filter(|p| p.alt && p.path == Path::new("/"))
        .collect();

    if packages.is_empty() {
        println!("{}", "No packages installed".red());
        return;
    }

    println!("\n{}", ":: Checking for updates...".bold());
    println!();

    let _ = crate::repo::find_package_in_repo("__nonexistent__", "__nonexistent__");

    struct Plan {
        folder_name: String,
        old_ver: String,
        new_pkg: Option<Package>,
    }

    let mut plans: Vec<Plan> = Vec::new();
    for pkg in &packages {
        let old_ver = pkg.version.clone();
        let new_pkg = find_package_in_repo(&pkg.name, &pkg.repo);
        plans.push(Plan {
            folder_name: pkg.name.clone(),
            old_ver,
            new_pkg,
        });
    }

    let mut to_update: Vec<&Plan> = Vec::new();
    let mut up_to_date: Vec<&Plan> = Vec::new();

    for p in &plans {
        match &p.new_pkg {
            Some(np) if version_cmp(&np.version, &p.old_ver) == Ordering::Greater => {
                to_update.push(p);
            }
            _ => {
                up_to_date.push(p);
            }
        }
    }

    let name_w = plans
        .iter()
        .map(|p| p.folder_name.len())
        .max()
        .unwrap_or(10)
        .max(10);
    let old_w = plans
        .iter()
        .map(|p| p.old_ver.len())
        .max()
        .unwrap_or(10)
        .max(10);

    for p in &plans {
        let new_ver = p
            .new_pkg
            .as_ref()
            .map(|np| np.version.clone())
            .unwrap_or_else(|| "—".to_string());

        let is_update = to_update.iter().any(|u| u.folder_name == p.folder_name);

        if is_update {
            println!(
                " {:<name_w$}  {:<old_w$}  →  {}",
                p.folder_name,
                p.old_ver,
                new_ver.green(),
                name_w = name_w,
                old_w = old_w,
            );
        } else {
            println!(
                " {:<name_w$}  {:<old_w$}     {}",
                p.folder_name,
                p.old_ver,
                "(up to date)".dimmed(),
                name_w = name_w,
                old_w = old_w,
            );
        }
    }

    println!();

    if to_update.is_empty() {
        println!("{}", "Nothing to do.".green());
        return;
    }

    if !crate::citadel::is_root() {
        if let Err(e) = crate::citadel::escalate(&[]) {
            eprintln!("{} {}", "error:".red().bold(), e);
            return;
        }
    }

    if !noconfirm {
        println!(
            "{}",
            format!(
                ":: {} package(s) will be updated. Proceed? [Y/n]",
                to_update.len()
            )
            .bold()
        );
        std::io::stdout().flush().unwrap();

        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        if input.trim().to_lowercase() == "n" {
            println!("{}", "Cancelled.".yellow());
            return;
        }
    }

    println!();
    let mut updated = 0;
    for p in &to_update {
        let np = p.new_pkg.as_ref().unwrap();
        print!(
            " {} {} → {} ... ",
            p.folder_name.cyan(),
            p.old_ver.red(),
            np.version.green()
        );
        std::io::stdout().flush().unwrap();

        if let Err(e) = do_upgrade(&p.folder_name, np) {
            println!("{}", format!("failed: {}", e).red());
            continue;
        }
        println!("{}", "done".green());
        updated += 1;
    }

    println!();
    println!(
        "{}",
        format!(":: {} package(s) updated.", updated).green().bold()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_numeric_versions() {
        assert_eq!(version_cmp("1.2.3", "1.2.10"), Ordering::Less);
        assert_eq!(version_cmp("2.0-1", "2.0-2"), Ordering::Less);
        assert_eq!(version_cmp("1:2.0", "2.0"), Ordering::Greater);
        assert_eq!(version_cmp("1:2.0", "2:1.0"), Ordering::Less);
        assert_eq!(version_cmp("1.0", "1.0"), Ordering::Equal);
    }
}
