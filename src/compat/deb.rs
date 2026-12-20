//! Debian tool compatibility: dpkg, dpkg-query, diversions, statoverrides,
//! triggers, alternatives, debconf and ucf.

use super::{host_arch, package_db, version, Ctx, PkgInfo};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

// ─────────────────────────────────────────────────────────────────────────────
// Small state helpers
// ─────────────────────────────────────────────────────────────────────────────

fn state_file(ctx: &Ctx, name: &str) -> PathBuf {
    let _ = fs::create_dir_all(&ctx.state);
    ctx.state.join(name)
}

fn load_toml<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_toml<T: serde::Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = toml::to_string_pretty(value) {
        let _ = fs::write(path, text);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Status output and query formatting
// ─────────────────────────────────────────────────────────────────────────────

fn status_block(pkg: &PkgInfo) -> String {
    let mut out = String::new();
    out.push_str(&format!("Package: {}\n", pkg.name));
    out.push_str(&format!("Status: {}\n", pkg.status));
    out.push_str("Priority: optional\n");
    out.push_str("Section: misc\n");
    out.push_str("Maintainer: CIT <cit@localhost>\n");
    out.push_str(&format!("Architecture: {}\n", pkg.arch));
    out.push_str(&format!("Version: {}\n", pkg.version));
    out.push_str("Installed-Size: 0\n");
    out.push_str("Multi-Arch: foreign\n");
    out.push_str(&format!("Description: {}\n", pkg.description));
    out
}

fn field(pkg: &PkgInfo, name: &str) -> String {
    match name {
        "Package" | "binary:Package" | "source:Package" => pkg.name.clone(),
        "Version" | "source:Version" | "binary:Version" => pkg.version.clone(),
        "Architecture" => pkg.arch.clone(),
        "Status" => pkg.status.clone(),
        "db:Status-Abbrev" => pkg.status_abbrev().to_string(),
        "db:Status-Status" => pkg.status_status().to_string(),
        "db:Status-Want" => "install".to_string(),
        "db:Status-Eflag" => "ok".to_string(),
        "Description" => pkg.description.clone(),
        "Installed-Size" => "0".to_string(),
        "Essential" => "no".to_string(),
        "Priority" => "optional".to_string(),
        "Section" => "misc".to_string(),
        "Maintainer" => "CIT <cit@localhost>".to_string(),
        "Multi-Arch" => "foreign".to_string(),
        "Source" => pkg.name.clone(),
        _ => String::new(),
    }
}

fn expand_format(format: &str, pkg: &PkgInfo) -> String {
    let mut out = String::with_capacity(format.len());
    let mut chars = format.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                let mut name = String::new();
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    name.push(c);
                }
                let name = name.split(';').next().unwrap_or("").trim();
                out.push_str(&field(pkg, name));
            }
            other => out.push(other),
        }
    }
    out
}

fn glob_match(pattern: &str, text: &str) -> bool {
    fn inner(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            b'*' => {
                let rest = &p[1..];
                if inner(rest, t) {
                    return true;
                }
                for i in 0..t.len() {
                    if inner(rest, &t[i + 1..]) {
                        return true;
                    }
                }
                false
            }
            b'?' => !t.is_empty() && inner(&p[1..], &t[1..]),
            c => !t.is_empty() && t[0] == c && inner(&p[1..], &t[1..]),
        }
    }
    inner(pattern.as_bytes(), text.as_bytes())
}

fn matches_name(pkg: &PkgInfo, pattern: &str) -> bool {
    let pattern = pattern.split(':').next().unwrap_or(pattern);
    let name = pkg.name.split(':').next().unwrap_or(&pkg.name);
    if pattern.contains('*') || pattern.contains('?') {
        glob_match(pattern, name)
    } else {
        pattern == name
    }
}

fn select(packages: &BTreeMap<String, PkgInfo>, patterns: &[String]) -> (Vec<PkgInfo>, bool) {
    if patterns.is_empty() {
        let mut all: Vec<PkgInfo> = packages.values().cloned().collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        return (all, false);
    }

    let mut selected = BTreeMap::new();
    let mut missing = false;
    for pattern in patterns {
        let mut found = false;
        for pkg in packages.values() {
            if matches_name(pkg, pattern) {
                selected.insert(pkg.name.clone(), pkg.clone());
                found = true;
            }
        }
        if !found {
            missing = true;
        }
    }
    (selected.into_values().collect(), missing)
}

fn print_missing(package: &str, installed_only: bool) {
    if installed_only {
        eprintln!("dpkg-query: no packages found matching {}", package);
    } else {
        eprintln!(
            "dpkg-query: package '{}' is not installed and no information is available",
            package
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// dpkg
// ─────────────────────────────────────────────────────────────────────────────

pub fn dpkg(ctx: &Ctx, args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("dpkg: error: need an action option");
        return 2;
    }

    if args.iter().any(|a| a == "--version" || a == "--license") {
        println!("Debian 'dpkg' package management program version 1.22.0 (cit compat).");
        return 0;
    }
    if args.iter().any(|a| a == "--print-architecture") {
        println!("{}", host_arch());
        return 0;
    }
    if args.iter().any(|a| a == "--print-foreign-architectures") {
        return 0;
    }

    let mut command: Option<&str> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--compare-versions" => {
                let rest: Vec<&str> = args[i + 1..]
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|s| !s.starts_with("--"))
                    .collect();
                if rest.len() < 3 {
                    eprintln!("dpkg: error: --compare-versions needs three arguments");
                    return 2;
                }
                return match version::matches(rest[0], rest[1], rest[2]) {
                    Some(true) => 0,
                    Some(false) => 1,
                    None => {
                        // dpkg names the offending argument, not both. Scripts
                        // such as ca-certificates' postinst rely on the failure
                        // exit status, but matching the message makes the
                        // output look like a real dpkg install.
                        let bad = if version::DebianVersion::parse(rest[0]).is_none() {
                            rest[0]
                        } else {
                            rest[2]
                        };
                        if bad.is_empty() {
                            eprintln!(
                                "dpkg: error: version '' has bad syntax: version string is empty"
                            );
                        } else {
                            eprintln!("dpkg: error: version '{}' has bad syntax", bad);
                        }
                        2
                    }
                };
            }
            "--root" | "--instdir" | "--admindir" | "--log" | "--status-fd" | "--color" => {
                i += 2;
                continue;
            }
            s if s.starts_with("--root=")
                || s.starts_with("--instdir=")
                || s.starts_with("--admindir=")
                || s.starts_with("--log=")
                || s.starts_with("--status-fd=")
                || s.starts_with("--color=")
                || s.starts_with("--force-")
                || s.starts_with("--no-force-")
                || s == "--quiet"
                || s == "--verbose"
                || s == "--debug"
                || s == "--no-debsig"
                || s == "--force-script-chrootless" =>
            {
                i += 1;
                continue;
            }
            "--get-selections" => {
                command = Some("get-selections");
                i += 1;
            }
            "--set-selections" => {
                command = Some("set-selections");
                i += 1;
            }
            "--clear-selections" => {
                command = Some("clear-selections");
                i += 1;
            }
            "-s" | "--status" => {
                command = Some("status");
                i += 1;
            }
            "-L" | "--listfiles" => {
                command = Some("listfiles");
                i += 1;
            }
            "-S" | "--search" => {
                command = Some("search");
                i += 1;
            }
            "-l" | "--list" => {
                command = Some("list");
                i += 1;
            }
            "--audit"
            | "--triggers-only"
            | "--configure"
            | "--unpack"
            | "--install"
            | "-i"
            | "--remove"
            | "-r"
            | "--purge"
            | "-P"
            | "--verify"
            | "-V"
            | "--add-architecture"
            | "--remove-architecture"
            | "--update-avail"
            | "--merge-avail"
            | "--clear-avail"
            | "--forget-old-unavail" => {
                command = Some("transaction");
                i += 1;
            }
            s if s.starts_with('-') => {
                // Unknown options are ignored, just like an option dpkg does
                // not understand would normally be a hard error. For the
                // compatibility layer, continuing is more useful.
                i += 1;
            }
            _ => {
                positional.push(arg.to_string());
                i += 1;
            }
        }
    }

    let packages = package_db(ctx);
    match command {
        Some("get-selections") => {
            for (name, pkg) in &packages {
                if pkg.installed() {
                    println!("{}\tinstall", name);
                }
            }
            0
        }
        Some("set-selections") => {
            let mut input = String::new();
            let _ = io::stdin().read_to_string(&mut input);
            0
        }
        Some("clear-selections") => 0,
        Some("transaction") => 0,
        Some("list") => {
            let (selected, _) = select(&packages, &positional);
            println!("Desired=Unknown/Install/Remove/Purge/Hold");
            println!(
                "| Status=Not/Inst/Conf-files/Unpacked/halF-conf/Half-inst/trig-aWait/Trig-pend"
            );
            println!("|/ Err?=(none)/Reinst-required (Status,Err: uppercase=bad)");
            println!("||/ Name           Version      Architecture Description");
            println!(
                "+++-==============-============-============-================================="
            );
            for pkg in selected {
                let status = if pkg.installed() {
                    "ii "
                } else if pkg.status.ends_with("config-files") {
                    "rc "
                } else {
                    "un "
                };
                let desc: String = pkg.description.chars().take(48).collect();
                println!(
                    "{}  {:<13} {:<12} {:<12} {}",
                    status, pkg.name, pkg.version, pkg.arch, desc
                );
            }
            0
        }
        Some("status") => {
            if positional.is_empty() {
                eprintln!("dpkg: error: --status needs a package name");
                return 2;
            }
            let mut rc = 0;
            for pattern in &positional {
                let (selected, _) = select(&packages, std::slice::from_ref(pattern));
                if selected.is_empty() {
                    print_missing(pattern, false);
                    rc = 1;
                } else {
                    for pkg in selected {
                        print!("{}", status_block(&pkg));
                        println!();
                    }
                }
            }
            rc
        }
        Some("listfiles") => {
            if positional.is_empty() {
                eprintln!("dpkg: error: --listfiles needs a package name");
                return 2;
            }
            let mut rc = 0;
            for pattern in &positional {
                let (selected, _) = select(&packages, std::slice::from_ref(pattern));
                if selected.is_empty() {
                    print_missing(pattern, false);
                    rc = 1;
                } else {
                    for pkg in selected {
                        for file in &pkg.files {
                            println!("{}", file);
                        }
                    }
                }
            }
            rc
        }
        Some("search") => {
            if positional.is_empty() {
                eprintln!("dpkg: error: --search needs a file name");
                return 2;
            }
            let mut rc = 0;
            for pattern in &positional {
                let mut found = false;
                for pkg in packages.values() {
                    let owned = pkg.files.iter().any(|file| {
                        if pattern.contains('*') || pattern.contains('?') {
                            glob_match(pattern, file)
                        } else {
                            file == pattern
                        }
                    });
                    if owned {
                        println!("{}: {}", pkg.name, pattern);
                        found = true;
                    }
                }
                if !found {
                    eprintln!("dpkg-query: no path found matching pattern {}", pattern);
                    rc = 1;
                }
            }
            rc
        }
        _ => {
            eprintln!("dpkg: error: unsupported action (CIT compatibility layer)");
            2
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// dpkg-query
// ─────────────────────────────────────────────────────────────────────────────

pub fn dpkg_query(ctx: &Ctx, args: &[String]) -> i32 {
    let mut action = "show";
    let mut format: Option<String> = None;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-W" | "--show" => action = "show",
            "-s" | "--status" => action = "status",
            "-L" | "--listfiles" => action = "listfiles",
            "-S" | "--search" => action = "search",
            "-l" | "--list" => action = "list",
            "-f" | "--showformat" => {
                i += 1;
                if i < args.len() {
                    format = Some(args[i].clone());
                }
            }
            "--root" | "--admindir" | "--instdir" | "--load-avail" | "--status-fd" => {
                i += 2;
                continue;
            }
            s if s.starts_with("--showformat=") => {
                format = Some(s["--showformat=".len()..].to_string());
            }
            s if s.starts_with("-f") && s.len() > 2 => {
                let mut value = &s[2..];
                if let Some(stripped) = value.strip_prefix('=') {
                    value = stripped;
                }
                format = Some(value.to_string());
            }
            s if s.starts_with("--root=")
                || s.starts_with("--admindir=")
                || s.starts_with("--instdir=")
                || s.starts_with("--load-avail=") =>
            {
                i += 1;
                continue;
            }
            s if s.starts_with('-') => {}
            _ => positional.push(arg.to_string()),
        }
        i += 1;
    }

    let packages = package_db(ctx);
    match action {
        "show" => {
            let (selected, missing) = select(&packages, &positional);
            let format = format.unwrap_or_else(|| "${binary:Package}\t${Version}\n".to_string());
            for pkg in &selected {
                print!("{}", expand_format(&format, pkg));
            }
            if missing {
                for p in &positional {
                    if !packages.values().any(|pkg| matches_name(pkg, p)) {
                        eprintln!("dpkg-query: no packages found matching {}", p);
                    }
                }
                return 1;
            }
            0
        }
        "status" => {
            let (selected, _) = select(&packages, &positional);
            let mut rc = 0;
            for pattern in &positional {
                let mut found = false;
                for pkg in &selected {
                    if matches_name(pkg, pattern) {
                        print!("{}", status_block(pkg));
                        println!();
                        found = true;
                    }
                }
                if !found {
                    print_missing(pattern, false);
                    rc = 1;
                }
            }
            rc
        }
        "listfiles" => {
            let (selected, _) = select(&packages, &positional);
            let mut rc = 0;
            for pattern in &positional {
                let mut found = false;
                for pkg in &selected {
                    if matches_name(pkg, pattern) {
                        for file in &pkg.files {
                            println!("{}", file);
                        }
                        found = true;
                    }
                }
                if !found {
                    print_missing(pattern, false);
                    rc = 1;
                }
            }
            rc
        }
        "search" => {
            let mut rc = 0;
            for pattern in &positional {
                let mut found = false;
                for pkg in packages.values() {
                    let owned = pkg.files.iter().any(|file| {
                        if pattern.contains('*') || pattern.contains('?') {
                            glob_match(pattern, file)
                        } else {
                            file == pattern
                        }
                    });
                    if owned {
                        println!("{}: {}", pkg.name, pattern);
                        found = true;
                    }
                }
                if !found {
                    eprintln!("dpkg-query: no path found matching pattern {}", pattern);
                    rc = 1;
                }
            }
            rc
        }
        "list" => {
            let (selected, _) = select(&packages, &positional);
            for pkg in selected {
                let desc: String = pkg.description.chars().take(48).collect();
                println!(
                    "{}  {:<24} {:<14} {:<10} {}",
                    pkg.status_abbrev(),
                    pkg.name,
                    pkg.version,
                    pkg.arch,
                    desc
                );
            }
            0
        }
        _ => 2,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// dpkg-divert
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct Diversions {
    #[serde(default)]
    entries: Vec<Diversion>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct Diversion {
    path: String,
    divert: String,
    #[serde(default)]
    package: String,
    #[serde(default)]
    rename: bool,
}

pub fn dpkg_divert(ctx: &Ctx, args: &[String]) -> i32 {
    let path = state_file(ctx, "diversions.toml");
    let mut state: Diversions = load_toml(&path);

    let mut command = "add";
    let mut divert: Option<String> = None;
    let mut package = "LOCAL".to_string();
    let mut rename = false;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--list" | "-l" => command = "list",
            "--truename" => command = "truename",
            "--add" => command = "add",
            "--remove" => command = "remove",
            "--rename" => rename = true,
            "--no-rename" => rename = false,
            "--divert" => {
                i += 1;
                if i < args.len() {
                    divert = Some(args[i].clone());
                }
            }
            "--package" => {
                i += 1;
                if i < args.len() {
                    package = args[i].clone();
                }
            }
            "--local" => package = "LOCAL".to_string(),
            "--admindir" | "--instdir" | "--root" => i += 1,
            "--quiet" | "--verbose" | "--test" => {}
            s if s.starts_with("--divert=") => divert = Some(s["--divert=".len()..].to_string()),
            s if s.starts_with("--package=") => {
                package = s["--package=".len()..].to_string();
            }
            s if s.starts_with("--admindir=")
                || s.starts_with("--instdir=")
                || s.starts_with("--root=") => {}
            s if s.starts_with('-') => {}
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }

    match command {
        "list" => {
            for entry in &state.entries {
                let who = if entry.package.is_empty() || entry.package == "LOCAL" {
                    "local".to_string()
                } else {
                    entry.package.clone()
                };
                println!("diversion of {} to {} by {}", entry.path, entry.divert, who);
            }
            0
        }
        "truename" => {
            let Some(path) = positional.first() else {
                return 2;
            };
            if let Some(entry) = state.entries.iter().find(|e| e.path == *path) {
                println!("{}", entry.divert);
            } else {
                println!("{}", path);
            }
            0
        }
        "remove" => {
            let Some(target) = positional.first() else {
                return 2;
            };
            if let Some(pos) = state.entries.iter().position(|e| e.path == *target) {
                let entry = state.entries.remove(pos);
                if entry.rename {
                    let real = ctx.rooted(&entry.path);
                    let diverted = ctx.rooted(&entry.divert);
                    if diverted.exists() && !real.exists() {
                        let _ = fs::create_dir_all(real.parent().unwrap_or(Path::new("/")));
                        let _ = fs::rename(&diverted, &real);
                    }
                }
                save_toml(&path, &state);
            }
            0
        }
        _ => {
            let Some(target) = positional.first() else {
                return 2;
            };
            let target = if target.starts_with('/') {
                target.clone()
            } else {
                format!("/{}", target)
            };
            let divert_path = match divert {
                Some(value) => value,
                None => {
                    eprintln!("dpkg-divert: error: --divert needs a filename");
                    return 2;
                }
            };
            if !divert_path.starts_with('/') {
                eprintln!("dpkg-divert: error: diversion target must be absolute");
                return 2;
            }
            if let Some(existing) = state.entries.iter_mut().find(|e| e.path == target) {
                existing.divert = divert_path.clone();
                existing.package = package;
                existing.rename = rename;
            } else {
                state.entries.push(Diversion {
                    path: target.clone(),
                    divert: divert_path.clone(),
                    package,
                    rename,
                });
            }
            if rename {
                let real = ctx.rooted(&target);
                let diverted = ctx.rooted(&divert_path);
                if real.exists() && !diverted.exists() {
                    let _ = fs::create_dir_all(diverted.parent().unwrap_or(Path::new("/")));
                    let _ = fs::rename(&real, &diverted);
                }
            }
            save_toml(&path, &state);
            0
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// dpkg-statoverride
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct StatOverrides {
    #[serde(default)]
    entries: Vec<StatOverride>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct StatOverride {
    path: String,
    user: String,
    group: String,
    mode: String,
}

pub fn dpkg_statoverride(ctx: &Ctx, args: &[String]) -> i32 {
    let file = state_file(ctx, "statoverride.toml");
    let mut state: StatOverrides = load_toml(&file);

    let mut command = "add";
    let mut positional = Vec::new();
    let mut apply = true;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--list" | "-l" => command = "list",
            "--add" => command = "add",
            "--remove" => command = "remove",
            "--update" => apply = true,
            "--no-update" => apply = false,
            "--admindir" | "--instdir" | "--root" => i += 1,
            "--quiet" | "--force-all" | "--force" | "--verbose" => {}
            s if s.starts_with("--admindir=")
                || s.starts_with("--instdir=")
                || s.starts_with("--root=")
                || s.starts_with("--force") => {}
            s if s.starts_with('-') => {}
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }

    match command {
        "list" => {
            if let Some(target) = positional.first() {
                if let Some(entry) = state.entries.iter().find(|e| &e.path == target) {
                    println!(
                        "{} {} {} {}",
                        entry.user, entry.group, entry.mode, entry.path
                    );
                    return 0;
                }
                return 1;
            }
            for entry in &state.entries {
                println!(
                    "{} {} {} {}",
                    entry.user, entry.group, entry.mode, entry.path
                );
            }
            0
        }
        "remove" => {
            let Some(target) = positional.first() else {
                return 2;
            };
            state.entries.retain(|e| &e.path != target);
            save_toml(&file, &state);
            0
        }
        _ => {
            if positional.len() < 4 {
                eprintln!("dpkg-statoverride: error: --add needs path user group mode");
                return 2;
            }
            let entry = StatOverride {
                path: positional[0].clone(),
                user: positional[1].clone(),
                group: positional[2].clone(),
                mode: positional[3].clone(),
            };
            state.entries.retain(|e| e.path != entry.path);
            state.entries.push(entry.clone());
            save_toml(&file, &state);
            if apply {
                apply_statoverride(ctx, &entry);
            }
            0
        }
    }
}

fn apply_statoverride(ctx: &Ctx, entry: &StatOverride) {
    use std::os::unix::fs::PermissionsExt;
    let path = ctx.rooted(&entry.path);
    if !path.exists() {
        return;
    }
    if let Ok(mode) = u32::from_str_radix(entry.mode.trim_start_matches("0o"), 8) {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
    }
    let uid = resolve_id("/etc/passwd", &entry.user);
    let gid = resolve_id("/etc/group", &entry.group);
    if let (Some(uid), Some(gid)) = (uid, gid) {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) {
            unsafe {
                libc::chown(cpath.as_ptr(), uid, gid);
            }
        }
    }
}

fn resolve_id(file: &str, value: &str) -> Option<u32> {
    if let Ok(id) = value.parse::<u32>() {
        return Some(id);
    }
    let text = fs::read_to_string(file).ok()?;
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 3 && fields[0] == value {
            return fields[2].parse().ok();
        }
    }
    None
}

// ─────────────────────────────────────────────────────────────────────────────
// dpkg-trigger / dpkg-maintscript-helper
// ─────────────────────────────────────────────────────────────────────────────

pub fn dpkg_trigger(ctx: &Ctx, args: &[String]) -> i32 {
    let mut name = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--no-await" | "--await" | "--no-act" | "--verbose" | "--quiet" => {}
            "--admindir" | "--instdir" | "--root" => i += 1,
            s if s.starts_with("--admindir=")
                || s.starts_with("--instdir=")
                || s.starts_with("--root=") => {}
            s if s.starts_with('-') => {}
            _ => name = args[i].clone(),
        }
        i += 1;
    }
    if name.is_empty() {
        return 2;
    }
    let log = state_file(ctx, "triggers.log");
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&log) {
        let _ = writeln!(file, "{}\t{}", ctx.pkg, name);
    }
    0
}

pub fn maintscript_helper(_ctx: &Ctx, args: &[String]) -> i32 {
    let Some(command) = args.first().map(|s| s.as_str()) else {
        return 2;
    };
    if command == "supports" {
        let supported = matches!(
            args.get(1).map(|s| s.as_str()),
            Some("rm_conffile" | "mv_conffile" | "symlink_to_dir" | "dir_to_symlink")
        );
        return if supported { 0 } else { 1 };
    }
    if command == "mv_conffile" {
        // dpkg-maintscript-helper mv_conffile old new [version [package]]
        if let (Some(old), Some(new)) = (args.get(1), args.get(2)) {
            let root = std::env::var("DPKG_ROOT").unwrap_or_default();
            let old_path = Path::new(&root).join(old.trim_start_matches('/'));
            let new_path = Path::new(&root).join(new.trim_start_matches('/'));
            if old_path.exists() && !new_path.exists() {
                if let Some(parent) = new_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::rename(&old_path, &new_path);
            }
        }
    }
    0
}

// ─────────────────────────────────────────────────────────────────────────────
// update-alternatives
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct AltState {
    #[serde(default)]
    groups: BTreeMap<String, AltGroup>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct AltGroup {
    #[serde(default)]
    link: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    current: String,
    #[serde(default)]
    choices: Vec<AltChoice>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct AltChoice {
    path: String,
    #[serde(default)]
    priority: i64,
    #[serde(default)]
    slaves: Vec<AltSlave>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct AltSlave {
    link: String,
    path: String,
}

pub fn update_alternatives(ctx: &Ctx, args: &[String]) -> i32 {
    let file = state_file(ctx, "alternatives.toml");
    let mut state: AltState = load_toml(&file);

    if args.iter().any(|a| a == "--version") {
        println!("update-alternatives 1.22.0 (cit compat)");
        return 0;
    }
    if args.iter().any(|a| a == "--help") {
        println!("update-alternatives: CIT compatibility implementation");
        return 0;
    }

    let mut action: Option<&str> = None;
    let mut changed = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--install" => {
                action = Some("install");
                i += 1;
                if i + 3 >= args.len() {
                    eprintln!("update-alternatives: error: --install needs 4 arguments");
                    return 2;
                }
                let link = args[i].clone();
                let name = args[i + 1].clone();
                let path = args[i + 2].clone();
                let priority = args[i + 3].parse::<i64>().unwrap_or(0);
                i += 4;
                let mut slaves = Vec::new();
                while i + 3 < args.len() && args[i] == "--slave" {
                    slaves.push(AltSlave {
                        link: args[i + 1].clone(),
                        path: args[i + 3].clone(),
                    });
                    i += 4;
                }
                let group = state.groups.entry(name.clone()).or_default();
                if group.link.is_empty() {
                    group.link = link;
                }
                group.choices.retain(|choice| choice.path != path);
                group.choices.push(AltChoice {
                    path,
                    priority,
                    slaves,
                });
                changed = true;
            }
            "--slave" => {
                // A slave outside --install is malformed; skip its 3 values.
                i += 4;
                continue;
            }
            "--remove" => {
                action = Some("remove");
                i += 1;
                if i + 1 >= args.len() {
                    return 2;
                }
                let name = args[i].clone();
                let path = args[i + 1].clone();
                if let Some(group) = state.groups.get_mut(&name) {
                    group.choices.retain(|choice| choice.path != path);
                }
                changed = true;
                i += 2;
                continue;
            }
            "--remove-all" => {
                action = Some("remove-all");
                i += 1;
                if i < args.len() {
                    state.groups.remove(&args[i]);
                    changed = true;
                    i += 1;
                }
                continue;
            }
            "--set" => {
                action = Some("set");
                i += 1;
                if i + 1 >= args.len() {
                    return 2;
                }
                let name = args[i].clone();
                let path = args[i + 1].clone();
                if let Some(group) = state.groups.get_mut(&name) {
                    if group.choices.iter().any(|c| c.path == path) {
                        group.mode = "manual".to_string();
                        group.current = path;
                    }
                }
                changed = true;
                i += 2;
                continue;
            }
            "--auto" => {
                action = Some("auto");
                i += 1;
                if i < args.len() {
                    if let Some(group) = state.groups.get_mut(&args[i]) {
                        group.mode = "auto".to_string();
                        group.current.clear();
                    }
                    changed = true;
                    i += 1;
                }
                continue;
            }
            "--display" => {
                action = Some("display");
                i += 1;
                if i < args.len() {
                    display_alternative(&args[i], state.groups.get(&args[i]));
                    i += 1;
                }
                continue;
            }
            "--query" => {
                action = Some("query");
                i += 1;
                if i < args.len() {
                    query_alternative(&args[i], state.groups.get(&args[i]));
                    i += 1;
                }
                continue;
            }
            "--list" => {
                action = Some("list");
                i += 1;
                if i < args.len() {
                    if let Some(group) = state.groups.get(&args[i]) {
                        for choice in &group.choices {
                            println!("{} - priority {}", choice.path, choice.priority);
                        }
                    }
                    i += 1;
                }
                continue;
            }
            "--get-selections" => {
                for (name, group) in &state.groups {
                    println!(
                        "{} {}",
                        name,
                        if group.mode == "manual" {
                            "manual"
                        } else {
                            "auto"
                        }
                    );
                }
                return 0;
            }
            "--all" => {
                for (name, group) in &state.groups {
                    display_alternative(name, Some(group));
                }
                return 0;
            }
            "--config" => {
                action = Some("config");
                i += 1;
                if i < args.len() {
                    if let Some(group) = state.groups.get_mut(&args[i]) {
                        group.mode = "auto".to_string();
                        group.current.clear();
                    }
                    changed = true;
                    i += 1;
                }
                continue;
            }
            "--altdir" | "--admindir" | "--instdir" | "--root" | "--log" => i += 1,
            "--quiet" | "--verbose" | "--force" | "--skip-auto" | "--debug" => {}
            s if s.starts_with('-') => {}
            _ => {}
        }
        i += 1;
    }

    if changed {
        save_toml(&file, &state);
        let names: Vec<String> = state.groups.keys().cloned().collect();
        for name in names {
            let group = state.groups.get(&name).cloned().unwrap_or_default();
            apply_alternative(ctx, &name, &group);
        }
    }

    match action {
        Some("set") | Some("auto") | Some("install") | Some("remove") => 0,
        _ => 0,
    }
}

fn best_choice(group: &AltGroup) -> Option<&AltChoice> {
    group.choices.iter().max_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| b.path.cmp(&a.path))
    })
}

fn selected_choice(group: &AltGroup) -> Option<&AltChoice> {
    if group.mode == "manual" && !group.current.is_empty() {
        if let Some(choice) = group.choices.iter().find(|c| c.path == group.current) {
            return Some(choice);
        }
    }
    if !group.current.is_empty() {
        if let Some(choice) = group.choices.iter().find(|c| c.path == group.current) {
            return Some(choice);
        }
    }
    best_choice(group)
}

fn apply_alternative(ctx: &Ctx, _name: &str, group: &AltGroup) {
    let Some(choice) = selected_choice(group) else {
        return;
    };
    let link = ctx.rooted(&group.link);
    if link.exists() && !link.is_symlink() {
        // dpkg refuses to replace a real file without --force. Keep it.
        return;
    }
    if let Some(parent) = link.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let target = ctx.rooted(&choice.path);
    let _ = fs::remove_file(&link);
    if target.exists() {
        use std::os::unix::fs::symlink;
        let _ = symlink(&target, &link);
    }
    for slave in &choice.slaves {
        let slink = ctx.rooted(&slave.link);
        if let Some(parent) = slink.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let starget = ctx.rooted(&slave.path);
        if starget.exists() {
            use std::os::unix::fs::symlink;
            let _ = fs::remove_file(&slink);
            let _ = symlink(&starget, &slink);
        }
    }
}

fn display_alternative(name: &str, group: Option<&AltGroup>) {
    let Some(group) = group else {
        eprintln!("update-alternatives: error: no alternatives for {}", name);
        return;
    };
    let mode = if group.mode == "manual" {
        "manual"
    } else {
        "auto"
    };
    println!("{} - {} mode", name, mode);
    if let Some(best) = best_choice(group) {
        println!("  link best version is {}", best.path);
    }
    if let Some(current) = selected_choice(group) {
        println!("  link currently points to {}", current.path);
    }
    if !group.link.is_empty() {
        println!("  link {} is {}", group.link, name);
    }
    for choice in &group.choices {
        println!("{} - priority {}", choice.path, choice.priority);
        for slave in &choice.slaves {
            println!(" slave {}: {}", slave.link, slave.path);
        }
    }
}

fn query_alternative(name: &str, group: Option<&AltGroup>) {
    let Some(group) = group else {
        return;
    };
    let mode = if group.mode == "manual" {
        "manual"
    } else {
        "auto"
    };
    println!("Name: {}", name);
    println!("Link: {}", group.link);
    println!("Status: {}", mode);
    if let Some(best) = best_choice(group) {
        println!("Best: {}", best.path);
    }
    if let Some(current) = selected_choice(group) {
        println!("Value: {}", current.path);
    }
    for choice in &group.choices {
        println!();
        println!("Alternative: {}", choice.path);
        println!("Priority: {}", choice.priority);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// debconf
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct DebconfState {
    #[serde(default)]
    values: BTreeMap<String, String>,
    #[serde(default)]
    seen: BTreeMap<String, String>,
    #[serde(default)]
    subst: BTreeMap<String, BTreeMap<String, String>>,
}

pub fn debconf(ctx: &Ctx, args: &[String]) -> i32 {
    let Some(op) = args.first().map(|s| s.as_str()) else {
        return 2;
    };
    let file = state_file(ctx, "debconf.toml");
    let mut state: DebconfState = load_toml(&file);

    let templates = ctx
        .templates
        .as_deref()
        .map(parse_templates)
        .unwrap_or_default();

    let value_for = |state: &DebconfState, name: &str| -> Option<String> {
        if let Some(value) = state.values.get(name) {
            return Some(substitute(value, state, name));
        }
        template_field(&templates, name, "default").map(|value| substitute(&value, state, name))
    };

    match op {
        "get" => {
            let Some(name) = args.get(1) else { return 2 };
            let value = value_for(&state, name).unwrap_or_default();
            println!("{}", value);
            0
        }
        "metaget" => {
            let Some(name) = args.get(1) else { return 2 };
            let field = args.get(2).map(|s| s.as_str()).unwrap_or("");
            let value = template_field(&templates, name, field)
                .map(|value| substitute(&value, &state, name))
                .unwrap_or_default();
            println!("{}", value);
            0
        }
        "fget" => {
            let Some(name) = args.get(1) else { return 2 };
            let field = args.get(2).map(|s| s.as_str()).unwrap_or("seen");
            let key = format!("{}::{}", name, field);
            println!(
                "{}",
                state
                    .seen
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| "false".to_string())
            );
            0
        }
        "fset" => {
            let (Some(name), Some(field), Some(value)) = (args.get(1), args.get(2), args.get(3))
            else {
                return 2;
            };
            state
                .seen
                .insert(format!("{}::{}", name, field), value.clone());
            save_toml(&file, &state);
            0
        }
        "set" => {
            let (Some(name), Some(value)) = (args.get(1), args.get(2)) else {
                return 2;
            };
            state.values.insert(name.clone(), value.clone());
            save_toml(&file, &state);
            0
        }
        "subst" => {
            let (Some(name), Some(key), Some(value)) = (args.get(1), args.get(2), args.get(3))
            else {
                return 2;
            };
            state
                .subst
                .entry(name.clone())
                .or_default()
                .insert(key.clone(), value.clone());
            save_toml(&file, &state);
            0
        }
        "purge" => {
            if let Some(name) = args.get(1) {
                state.values.remove(name);
                state.subst.remove(name);
                state
                    .seen
                    .retain(|key, _| !key.starts_with(&format!("{}::", name)));
            } else {
                state = DebconfState::default();
            }
            save_toml(&file, &state);
            0
        }
        "reset" => {
            state.seen.clear();
            save_toml(&file, &state);
            0
        }
        "clear" => {
            state.seen.clear();
            save_toml(&file, &state);
            0
        }
        "previous" => 1,
        "getlang" => {
            println!("C");
            0
        }
        _ => 0,
    }
}

fn substitute(value: &str, state: &DebconfState, name: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let key = &after[..end];
            if let Some(value) = state
                .subst
                .get(name)
                .and_then(|map| map.get(key))
                .cloned()
                .or_else(|| std::env::var(key).ok())
            {
                out.push_str(&value);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str("${");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

type Templates = BTreeMap<String, BTreeMap<String, String>>;

fn parse_templates(path: &Path) -> Templates {
    let Ok(text) = fs::read_to_string(path) else {
        return Templates::new();
    };
    let mut templates = Templates::new();
    for paragraph in text.split("\n\n") {
        let mut fields: BTreeMap<String, String> = BTreeMap::new();
        let mut current: Option<String> = None;
        for line in paragraph.lines() {
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some(key) = &current {
                    let entry = fields.entry(key.clone()).or_default();
                    if !entry.is_empty() {
                        entry.push('\n');
                    }
                    entry.push_str(line.trim_start());
                }
                continue;
            }
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim().to_ascii_lowercase();
                fields.insert(key.clone(), value.trim().to_string());
                current = Some(key);
            }
        }
        if let Some(name) = fields.get("template").cloned() {
            templates.insert(name, fields);
        }
    }
    templates
}

fn template_field(templates: &Templates, name: &str, field: &str) -> Option<String> {
    let fields = templates.get(name)?;
    let field = field.to_ascii_lowercase();
    let direct = fields.get(&field).cloned();
    direct
        .or_else(|| fields.get(&format!("{}-en", field)).cloned())
        .or_else(|| {
            fields
                .iter()
                .find(|(key, _)| key.starts_with(&format!("{}-", field)))
                .map(|(_, value)| value.clone())
        })
}

// ─────────────────────────────────────────────────────────────────────────────
// ucf
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct UcfState {
    #[serde(default)]
    entries: BTreeMap<String, UcfEntry>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct UcfEntry {
    #[serde(default)]
    package: String,
    #[serde(default)]
    installed: bool,
}

pub fn ucf(ctx: &Ctx, args: &[String]) -> i32 {
    let file = state_file(ctx, "ucf.toml");
    let mut state: UcfState = load_toml(&file);

    let mut force = false;
    let mut package = String::new();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--force" => force = true,
            "--three-way" | "--debconf-ok" | "--debconf" | "--purge" | "--verbose"
            | "--no-summary" | "-v" => {}
            "--state-dir" | "--package" | "--sum-file" | "--src-dir" => {
                i += 1;
                if args.get(i - 1).map(|s| s.as_str()) == Some("--package") {
                    if let Some(value) = args.get(i) {
                        package = value.clone();
                    }
                }
            }
            s if s.starts_with("--state-dir=")
                || s.starts_with("--sum-file=")
                || s.starts_with("--src-dir=") => {}
            s if s.starts_with("--package=") => {
                package = s["--package=".len()..].to_string();
            }
            s if s.starts_with('-') => {}
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }

    if positional.len() < 2 {
        eprintln!("ucf: error: expected <new-file> <destination>");
        return 2;
    }
    let source = PathBuf::from(&positional[positional.len() - 2]);
    let logical_dest = &positional[positional.len() - 1];
    let dest = ctx.rooted(logical_dest);

    let source_content = match fs::read(&source) {
        Ok(content) => content,
        Err(e) => {
            eprintln!("ucf: cannot read {}: {}", source.display(), e);
            return 1;
        }
    };

    if !dest.exists() {
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(&dest, &source_content) {
            eprintln!("ucf: cannot write {}: {}", dest.display(), e);
            return 1;
        }
        state.entries.insert(
            logical_dest.clone(),
            UcfEntry {
                package: package.clone(),
                installed: true,
            },
        );
        save_toml(&file, &state);
        return 0;
    }

    let existing = fs::read(&dest).unwrap_or_default();
    if existing == source_content {
        state.entries.insert(
            logical_dest.clone(),
            UcfEntry {
                package: package.clone(),
                installed: true,
            },
        );
        save_toml(&file, &state);
        return 0;
    }

    if force {
        let old = PathBuf::from(format!("{}.ucf-old", dest.display()));
        let _ = fs::copy(&dest, &old);
        let _ = fs::write(&dest, &source_content);
    } else {
        // Noninteractive default: keep the administrator's file and leave the
        // packaged version alongside it, exactly like ucf --three-way.
        let dist = PathBuf::from(format!("{}.ucf-dist", dest.display()));
        let _ = fs::write(&dist, &source_content);
    }
    state.entries.insert(
        logical_dest.clone(),
        UcfEntry {
            package,
            installed: true,
        },
    );
    save_toml(&file, &state);
    0
}

pub fn ucfq(ctx: &Ctx, args: &[String]) -> i32 {
    let file = state_file(ctx, "ucf.toml");
    let state: UcfState = load_toml(&file);
    let Some(target) = args.last() else {
        return 1;
    };
    if state.entries.contains_key(target) {
        return 0;
    }
    let dest = ctx.rooted(target);
    if PathBuf::from(format!("{}.ucf-dist", dest.display())).exists()
        || PathBuf::from(format!("{}.ucf-old", dest.display())).exists()
    {
        return 0;
    }
    1
}

pub fn ucfr(ctx: &Ctx, args: &[String]) -> i32 {
    let file = state_file(ctx, "ucf.toml");
    let mut state: UcfState = load_toml(&file);
    let package = args.first().cloned().unwrap_or_default();
    if let Some(target) = args.get(1) {
        state.entries.entry(target.clone()).or_default().package = package;
        save_toml(&file, &state);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ctx(tag: &str) -> Ctx {
        let root = std::env::temp_dir().join(format!(
            "cit-compat-deb-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        Ctx {
            pkg: "demo".into(),
            version: "1.2-3".into(),
            repo: "test".into(),
            tier: 4,
            alt: false,
            install_dir: root.clone(),
            state: root.join("state"),
            shim_dir: root.join("bin"),
            maint_script: "postinst".into(),
            templates: None,
        }
    }

    #[test]
    fn format_expansion() {
        let pkg = PkgInfo {
            name: "foo".into(),
            version: "1.2-3".into(),
            arch: "amd64".into(),
            status: "install ok installed".into(),
            description: "demo".into(),
            files: vec!["/usr/bin/foo".into()],
            reason: "explicit".into(),
            origin: "host".into(),
            depends: Vec::new(),
        };
        assert_eq!(
            expand_format("${binary:Package} ${Status} ${Architecture}\\n", &pkg),
            "foo install ok installed amd64\n"
        );
        assert_eq!(expand_format("${db:Status-Abbrev}", &pkg), "ii ");
        assert_eq!(expand_format("x\\ty", &pkg), "x\ty");
    }

    #[test]
    fn globs_match_package_names() {
        assert!(glob_match("lib*", "libc6"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "abbc"));
        assert!(glob_match("*", ""));
    }

    #[test]
    fn templates_parse_defaults_and_choices() {
        let dir = std::env::temp_dir().join(format!("cit-debconf-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("templates");
        fs::write(
            &path,
            "Template: demo/area\nType: select\nChoices: Europe, Etc\nDefault: Etc\nDescription: Area\n more text\n\nTemplate: demo/x\nType: string\n",
        )
        .unwrap();
        let templates = parse_templates(&path);
        assert_eq!(
            template_field(&templates, "demo/area", "default").as_deref(),
            Some("Etc")
        );
        assert_eq!(
            template_field(&templates, "demo/area", "choices").as_deref(),
            Some("Europe, Etc")
        );
        assert_eq!(
            template_field(&templates, "demo/area", "description").as_deref(),
            Some("Area\nmore text")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn substitution_uses_db_subst_values() {
        let mut state = DebconfState::default();
        state
            .subst
            .entry("demo/x".into())
            .or_default()
            .insert("value".into(), "hello".into());
        assert_eq!(
            substitute("${value} world", &state, "demo/x"),
            "hello world"
        );
        assert_eq!(substitute("${missing} world", &state, "demo/x"), " world");
    }

    #[test]
    fn compare_versions_and_self_status_work() {
        let ctx = temp_ctx("query");
        assert_eq!(
            dpkg(
                &ctx,
                &[
                    "--compare-versions".into(),
                    "1.0".into(),
                    "lt".into(),
                    "2.0".into()
                ]
            ),
            0
        );
        assert_eq!(
            dpkg(
                &ctx,
                &[
                    "--compare-versions".into(),
                    "1.0".into(),
                    "gt".into(),
                    "2.0".into()
                ]
            ),
            1
        );
        assert_eq!(dpkg_query(&ctx, &["-s".into(), "demo".into()]), 0);
        assert_eq!(
            dpkg_query(&ctx, &["-W".into(), "missing-package".into()]),
            1
        );
        let _ = fs::remove_dir_all(&ctx.install_dir);
    }

    #[test]
    fn alternatives_create_scoped_links() {
        let ctx = temp_ctx("alternatives");
        fs::create_dir_all(ctx.install_dir.join("usr/bin")).unwrap();
        fs::create_dir_all(ctx.install_dir.join("opt")).unwrap();
        fs::write(ctx.install_dir.join("opt/a"), "a").unwrap();
        fs::write(ctx.install_dir.join("opt/b"), "b").unwrap();

        assert_eq!(
            update_alternatives(
                &ctx,
                &[
                    "--install".into(),
                    "/usr/bin/demo".into(),
                    "demo".into(),
                    "/opt/a".into(),
                    "10".into()
                ]
            ),
            0
        );
        let link = ctx.install_dir.join("usr/bin/demo");
        assert_eq!(fs::read_link(&link).unwrap(), ctx.install_dir.join("opt/a"));

        assert_eq!(
            update_alternatives(
                &ctx,
                &[
                    "--install".into(),
                    "/usr/bin/demo".into(),
                    "demo".into(),
                    "/opt/b".into(),
                    "20".into()
                ]
            ),
            0
        );
        assert_eq!(fs::read_link(&link).unwrap(), ctx.install_dir.join("opt/b"));

        assert_eq!(
            update_alternatives(&ctx, &["--remove".into(), "demo".into(), "/opt/b".into()]),
            0
        );
        assert_eq!(fs::read_link(&link).unwrap(), ctx.install_dir.join("opt/a"));
        let _ = fs::remove_dir_all(&ctx.install_dir);
    }

    #[test]
    fn statoverride_listing_reports_missing_paths() {
        let ctx = temp_ctx("statoverride");
        assert_eq!(
            dpkg_statoverride(
                &ctx,
                &[
                    "--add".into(),
                    "/usr/bin/demo".into(),
                    "root".into(),
                    "root".into(),
                    "4755".into()
                ]
            ),
            0
        );
        assert_eq!(
            dpkg_statoverride(&ctx, &["--list".into(), "/usr/bin/demo".into()]),
            0
        );
        assert_eq!(
            dpkg_statoverride(&ctx, &["--list".into(), "/usr/bin/other".into()]),
            1
        );
        let _ = fs::remove_dir_all(&ctx.install_dir);
    }
}
