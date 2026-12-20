//! Helpers that are not package-manager specific: service managers, cache
//! builders, account tools and simple queries for foreign package managers.
//!
//! The rule is simple: if the host already provides a useful implementation,
//! use it — except during a normal (tier) install, where mutating the host is
//! forbidden. If nothing exists, do just enough to keep the maintainer script
//! working.

use super::{package_db, Ctx};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn dispatch(ctx: &Ctx, tool: &str, args: &[String]) -> i32 {
    match tool {
        "ischroot" => ischroot(args),
        "selinuxenabled" => 1,
        "restorecon" => 0,
        "ldconfig" => ldconfig(ctx, args),
        "systemctl" => systemctl(ctx, args),
        "service" | "invoke-rc.d" | "start-stop-daemon" => service_tool(ctx, tool, args),
        "update-rc.d" | "deb-systemd-helper" | "deb-systemd-invoke" => service_helper(tool, args),
        "update-ca-certificates" => update_ca_certificates(ctx, args),
        "getent" => getent(ctx, args),
        "perl" => perl(ctx, args),
        "pacman" => pacman(ctx, args),
        "pacman-key" => pacman_key(ctx, args),
        "pacman-conf" => pacman_conf(args),
        "vercmp" => vercmp(args),
        "apk" => apk(ctx, args),
        "xbps-query" => xbps_query(ctx, args),
        "xbps-uhelper" => xbps_uhelper(ctx, args),
        "xbps-pkgdb" => xbps_pkgdb(ctx, args),
        "xbps-reconfigure" => xbps_reconfigure(ctx, args),
        "xbps-alternatives" => xbps_alternatives(ctx, args),
        "xbps-install" | "xbps-remove" => {
            eprintln!("cit compat: {} handled by CIT; nothing to do", tool);
            0
        }
        "rpm" => rpm(ctx, args),
        "dnf" | "yum" | "zypper" => dnf_like(tool, args),
        "useradd" | "usermod" | "userdel" | "groupadd" | "groupmod" | "groupdel" | "adduser"
        | "addgroup" | "deluser" | "delgroup" => account_tool(ctx, tool, args),
        // Cache and integration helpers. They are meaningful only on the live
        // host; during a tier install the package is not part of the host.
        _ => {
            if ctx.root_env().is_some() {
                0
            } else if let Some(real) = find_real(ctx, tool) {
                run(&real, args)
            } else {
                0
            }
        }
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn find_real(ctx: &Ctx, tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if !ctx.shim_dir.as_os_str().is_empty() && dir == ctx.shim_dir {
            continue;
        }
        let candidate = dir.join(tool);
        if candidate == std::env::current_exe().unwrap_or_default() {
            continue;
        }
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn run(path: &Path, args: &[String]) -> i32 {
    match Command::new(path).args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("cit compat: {}: {}", path.display(), e);
            127
        }
    }
}

fn in_package(ctx: &Ctx, path: &Path) -> bool {
    path.starts_with(&ctx.install_dir)
}

fn ischroot(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--version") {
        println!("ischroot 2.41 (cit compat)");
        return 0;
    }
    if std::env::var_os("DPKG_ROOT")
        .filter(|v| !v.is_empty())
        .is_some()
    {
        // A tier install is deliberately treated like a chroot: maintainer
        // scripts should not try to probe host services.
        0
    } else {
        1
    }
}

fn ldconfig(ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("ldconfig (cit compat)");
        return 0;
    }
    if ctx.root_env().is_some() {
        // Library lookup for tier packages is handled by per-binary launchers,
        // never by a global loader cache.
        return 0;
    }
    if let Some(real) = find_real(ctx, "ldconfig") {
        return run(&real, args);
    }
    0
}

fn systemctl(ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--version") {
        println!("systemctl (cit compat)");
        return 0;
    }

    let normal = ctx.root_env().is_some();
    if !normal {
        if let Some(real) = find_real(ctx, "systemctl") {
            return run(&real, args);
        }
    }

    let command = args.first().map(|s| s.as_str()).unwrap_or("");
    match command {
        "is-enabled" | "is-active" | "is-failed" | "status" => {
            if command == "is-active" {
                3
            } else {
                1
            }
        }
        "show" => {
            // A few scripts parse `show --property Foo --value`; an empty
            // answer is the honest one when the unit is not running.
            0
        }
        "enable" | "disable" | "start" | "stop" | "restart" | "reload" | "reload-or-restart"
        | "try-restart" | "mask" | "unmask" | "daemon-reload" | "daemon-reexec"
        | "reset-failed" | "preset" | "preset-all" => 0,
        _ => 0,
    }
}

fn service_tool(ctx: &Ctx, tool: &str, args: &[String]) -> i32 {
    if !ctx.root_env().is_some() {
        if let Some(real) = find_real(ctx, tool) {
            return run(&real, args);
        }
    }
    if tool == "start-stop-daemon" {
        if args.iter().any(|a| a == "--status") {
            return 1;
        }
        return 0;
    }
    match args.first().map(|s| s.as_str()) {
        Some("status") => 1,
        _ => 0,
    }
}

fn service_helper(tool: &str, args: &[String]) -> i32 {
    let command = args.first().map(|s| s.as_str()).unwrap_or("");
    match command {
        "is-enabled" | "was-enabled" | "is-active" => 1,
        "update-state" | "reenable" => 0,
        _ => {
            let _ = tool;
            0
        }
    }
}

fn update_ca_certificates(ctx: &Ctx, args: &[String]) -> i32 {
    let Some(real) = find_real(ctx, "update-ca-certificates") else {
        // No helper: the certificates themselves were still unpacked by CIT.
        return 0;
    };

    if ctx.root_env().is_some() {
        if !in_package(ctx, &real) {
            // The host helper would update host trust stores.
            return 0;
        }
        if !args
            .iter()
            .any(|a| a == "--sysroot" || a.starts_with("--certsconf="))
        {
            let mut full = vec![
                "--sysroot".to_string(),
                ctx.install_dir.to_string_lossy().to_string(),
            ];
            full.extend_from_slice(args);
            return run(&real, &full);
        }
    }
    run(&real, args)
}

fn getent(_ctx: &Ctx, args: &[String]) -> i32 {
    if let Some(real) = find_real(_ctx, "getent") {
        return run(&real, args);
    }
    let Some(database) = args.first() else {
        return 2;
    };
    let Some(key) = args.get(1) else {
        return 2;
    };
    let file = match database.as_str() {
        "passwd" => "/etc/passwd",
        "group" => "/etc/group",
        _ => return 2,
    };
    let Ok(text) = std::fs::read_to_string(file) else {
        return 2;
    };
    for line in text.lines() {
        if line.split(':').next() == Some(key) {
            println!("{}", line);
            return 0;
        }
    }
    2
}

fn perl(ctx: &Ctx, args: &[String]) -> i32 {
    if let Some(real) = find_real(ctx, "perl") {
        return run(&real, args);
    }
    // libc6 probes debconf by running `perl -e ""` or `perl -e '1'`.
    if args.first().map(|s| s.as_str()) == Some("-e") {
        let expr = args.get(1).map(|s| s.trim()).unwrap_or("");
        if expr.is_empty() || expr == "1" {
            return 0;
        }
    }
    eprintln!("cit compat: perl is not installed");
    127
}

#[derive(Default)]
struct PacmanQuery {
    query: bool,
    quiet: bool,
    info: bool,
    list: bool,
    owned: bool,
    explicit: bool,
    deps: bool,
    unrequired: bool,
    foreign: bool,
    native: bool,
    search: bool,
    deptest: bool,
}

fn pacman(ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("Pacman v6.1.0 - cit compat");
        return 0;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: pacman <operation> [...]  (CIT compatibility layer)");
        println!("operations: -Q -Qi -Ql -Qo -Qe -Qd -Qt -Qm -Qn -Qs -T");
        return 0;
    }

    let packages = package_db(ctx);
    let mut query = PacmanQuery::default();
    let mut targets: Vec<String> = Vec::new();
    let mut transaction = false;
    let mut index = 0usize;

    while index < args.len() {
        let arg = &args[index];

        if arg == "--" {
            targets.extend(args[index + 1..].iter().cloned());
            break;
        }

        if let Some(long) = arg.strip_prefix("--") {
            let (name, has_value) = match long.split_once('=') {
                Some((name, _)) => (name, true),
                None => (long, false),
            };
            match name {
                "query" => query.query = true,
                "quiet" => query.quiet = true,
                "info" => query.info = true,
                "list" => query.list = true,
                "owns" => {
                    query.owned = true;
                    query.query = true;
                }
                "explicit" => {
                    query.explicit = true;
                    query.query = true;
                }
                "deps" => {
                    query.deps = true;
                    query.query = true;
                }
                "unrequired" => {
                    query.unrequired = true;
                    query.query = true;
                }
                "foreign" => {
                    query.foreign = true;
                    query.query = true;
                }
                "native" => {
                    query.native = true;
                    query.query = true;
                }
                "search" => {
                    query.search = true;
                    query.query = true;
                }
                "deptest" => {
                    query.deptest = true;
                    query.query = true;
                }
                "check" => query.query = true,
                "dbpath" | "root" | "cachedir" | "config" | "logfile" | "gpgdir" | "hookdir"
                | "arch" | "print-format" | "color" | "sysroot" | "ignore" | "ignoregroup"
                | "overwrite" | "assume-installed"
                    if !has_value =>
                {
                    index += 1;
                }
                "dbpath" | "root" | "cachedir" | "config" | "logfile" | "gpgdir" | "hookdir"
                | "arch" | "print-format" | "color" | "sysroot" | "ignore" | "ignoregroup"
                | "overwrite" | "assume-installed" => {}
                _ => {}
            }
        } else if arg.starts_with('-') && arg.len() > 1 {
            for ch in arg[1..].chars() {
                match ch {
                    'Q' => query.query = true,
                    'q' => query.quiet = true,
                    'i' => query.info = true,
                    'l' => query.list = true,
                    'o' => {
                        query.owned = true;
                        query.query = true;
                    }
                    'e' => {
                        query.explicit = true;
                        query.query = true;
                    }
                    'd' => {
                        query.deps = true;
                        query.query = true;
                    }
                    't' => {
                        query.unrequired = true;
                        query.query = true;
                    }
                    'm' => {
                        query.foreign = true;
                        query.query = true;
                    }
                    'n' => {
                        query.native = true;
                        query.query = true;
                    }
                    's' => {
                        query.search = true;
                        query.query = true;
                    }
                    'T' => {
                        query.deptest = true;
                        query.query = true;
                    }
                    'k' | 'g' => query.query = true,
                    'p' => {}
                    'S' | 'R' | 'U' | 'F' | 'D' => transaction = true,
                    _ => {}
                }
            }
        } else {
            targets.push(arg.clone());
        }

        index += 1;
    }

    if !query.query {
        if transaction {
            eprintln!("cit compat: pacman transactions are handled by CIT");
        }
        return 0;
    }

    if query.deptest {
        let mut missing = 0;
        for target in &targets {
            let base = dependency_base(target);
            if !packages
                .get(&base)
                .map(|pkg| pkg.installed())
                .unwrap_or(false)
            {
                println!("{}", target);
                missing += 1;
            }
        }
        return if missing == 0 { 0 } else { 127 };
    }

    let required: std::collections::HashSet<String> = packages
        .values()
        .flat_map(|pkg| pkg.depends.iter().cloned())
        .collect();

    let mut values: Vec<&super::PkgInfo> = packages
        .values()
        .filter(|pkg| pkg.installed())
        .filter(|pkg| !query.explicit || pkg.explicit())
        .filter(|pkg| !query.deps || !pkg.explicit())
        .filter(|pkg| !query.foreign || !pkg.native())
        .filter(|pkg| !query.native || pkg.native())
        .filter(|pkg| !query.unrequired || !required.contains(&pkg.name))
        .collect();
    values.sort_by(|a, b| a.name.cmp(&b.name));

    if query.search {
        let patterns: Vec<String> = targets.iter().map(|t| t.to_lowercase()).collect();
        let mut found = 0;
        for pkg in values {
            let matches = patterns.is_empty()
                || patterns.iter().any(|pattern| {
                    pkg.name.to_lowercase().contains(pattern)
                        || pkg.description.to_lowercase().contains(pattern)
                });
            if !matches {
                continue;
            }
            found += 1;
            if query.quiet {
                println!("{}", pkg.name);
            } else {
                let origin = display_origin(pkg);
                println!("{}/{} {}", origin, pkg.name, pkg.version);
                if !pkg.description.is_empty() {
                    println!("    {}", pkg.description);
                }
            }
        }
        return if found > 0 { 0 } else { 1 };
    }

    if targets.is_empty() {
        for pkg in values {
            if query.quiet {
                println!("{}", pkg.name);
            } else {
                println!("{} {}", pkg.name, pkg.version);
            }
        }
        return 0;
    }

    let mut rc = 0;
    for target in &targets {
        if query.owned || target.starts_with('/') {
            let logical = ctx.logical_path(target);
            let mut found = false;
            for pkg in packages.values() {
                if pkg
                    .files
                    .iter()
                    .any(|file| file == target || file == &logical)
                {
                    if query.quiet {
                        println!("{}", pkg.name);
                    } else {
                        println!("{} is owned by {} {}", target, pkg.name, pkg.version);
                    }
                    found = true;
                }
            }
            if !found {
                eprintln!("error: No package owns {}", target);
                rc = 1;
            }
            continue;
        }

        let name = target
            .rsplit_once('/')
            .map(|(_, name)| name)
            .unwrap_or(target);
        match packages.get(name).filter(|pkg| pkg.installed()) {
            Some(pkg) if query.info => {
                println!("Name            : {}", pkg.name);
                println!("Version         : {}", pkg.version);
                println!("Description     : {}", pkg.description);
                println!("Architecture    : {}", pkg.arch);
                println!("Repository      : {}", display_origin(pkg));
                println!(
                    "Install Reason  : {}",
                    if pkg.explicit() {
                        "Explicitly installed"
                    } else {
                        "Installed as a dependency for another package"
                    }
                );
                if !pkg.depends.is_empty() {
                    println!("Depends On      : {}", pkg.depends.join("  "));
                }
            }
            Some(pkg) if query.list => {
                for file in &pkg.files {
                    if query.quiet {
                        println!("{}", file);
                    } else {
                        println!("{} {}", pkg.name, file);
                    }
                }
            }
            Some(pkg) if query.quiet => println!("{}", pkg.name),
            Some(pkg) => println!("{} {}", pkg.name, pkg.version),
            None => {
                eprintln!("error: package '{}' was not found", target);
                rc = 1;
            }
        }
    }
    rc
}

fn display_origin(pkg: &super::PkgInfo) -> &str {
    if pkg.origin.is_empty() {
        "local"
    } else {
        &pkg.origin
    }
}

/// Reduce a dependency expression to the package name.
///
/// Handles pacman (`glibc>=2.38`, `libfoo.so=1-64`), Debian (`libc6 (>= 2.34)`,
/// `python3:any`, `foo | bar`) and APK (`so:libc.musl-x86_64.so.1`) syntax.
fn dependency_base(dep: &str) -> String {
    let first = dep.split(['|', ',']).next().unwrap_or(dep).trim();
    let token = first.split_whitespace().next().unwrap_or(first);
    token
        .split(['<', '>', '=', '~', '(', '[', ':'])
        .next()
        .unwrap_or(token)
        .trim()
        .to_string()
}

fn pacman_key(ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("pacman-key 6.1.0 - cit compat");
        return 0;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: pacman-key [options]  (CIT compatibility layer)");
        return 0;
    }

    // Package hooks (notably archlinux-keyring) probe the keyring and then
    // populate it. CIT does not maintain a GPG trust database today, but the
    // operations must succeed so the rest of the hook can run on a system
    // without gpg or pacman-key.
    let gpgdir = ctx.fs_root().join("etc/pacman.d/gnupg");
    let _ = std::fs::create_dir_all(&gpgdir);
    0
}

fn pacman_conf(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("pacman-conf 6.1.0 - cit compat");
        return 0;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: pacman-conf [options] [<directive>...]");
        return 0;
    }

    let mut directives = Vec::new();
    let mut repo_list = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "--repo-list" => repo_list = true,
            "-v" | "--verbose" => {}
            "--config" | "--rootdir" | "--dbpath" | "--cachedir" | "--hookdir" | "--gpgdir"
            | "--logfile" | "--sysroot" | "--arch" => index += 1,
            value if value.starts_with('-') => {}
            _ => directives.push(arg.clone()),
        }
        index += 1;
    }

    if repo_list {
        for name in configured_repo_names() {
            println!("{}", name);
        }
        return 0;
    }

    if directives.is_empty() {
        for name in [
            "RootDir",
            "DBPath",
            "CacheDir",
            "HookDir",
            "GPGDir",
            "LogFile",
            "Architecture",
        ] {
            if let Some(value) = pacman_conf_value(name, &root_prefix()) {
                println!("{} = {}", name, value);
            }
        }
        return 0;
    }

    let mut rc = 0;
    for directive in &directives {
        match pacman_conf_value(directive, &root_prefix()) {
            Some(value) => println!("{}", value),
            None => rc = 1,
        }
    }
    rc
}

fn root_prefix() -> String {
    // pacman-conf is also used for tier installs; the hook context tells us
    // which root the package sees.
    let root = std::env::var("CIT_COMPAT_INSTALL_DIR").unwrap_or_else(|_| "/".to_string());
    if root == "/" {
        "/".to_string()
    } else {
        format!("{}/", root.trim_end_matches('/'))
    }
}

fn pacman_conf_value(name: &str, root: &str) -> Option<String> {
    Some(match name.to_ascii_lowercase().as_str() {
        "rootdir" => root.to_string(),
        "dbpath" => format!("{}var/lib/pacman/", root),
        "cachedir" => format!("{}var/cache/pacman/pkg/", root),
        "hookdir" => format!("{}etc/pacman.d/hooks/", root),
        "gpgdir" => format!("{}etc/pacman.d/gnupg/", root),
        "logfile" => format!("{}var/log/pacman.log", root),
        "architecture" => pacman_arch().to_string(),
        _ => return None,
    })
}

fn pacman_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86" => "i686",
        "arm" => "armv7h",
        "powerpc64" => "ppc64le",
        other => other,
    }
}

fn configured_repo_names() -> Vec<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let text = std::fs::read_to_string(format!("{}/.cit.conf", home)).unwrap_or_default();
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(inner) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        else {
            continue;
        };
        let name = inner.rsplit('/').next().unwrap_or(inner).trim();
        if !name.is_empty() && !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn vercmp(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: vercmp <ver1> <ver2>");
        return 0;
    }
    let versions: Vec<&str> = args
        .iter()
        .filter(|arg| arg.as_str() != "--")
        .map(String::as_str)
        .collect();
    if versions.len() < 2 {
        eprintln!("usage: vercmp <ver1> <ver2>");
        return 2;
    }

    let ordering = super::version::arch_vercmp(versions[0], versions[1]);
    println!(
        "{}",
        match ordering {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    );
    0
}

/// Native architecture name used by RPM, XBPS and APK (unlike Debian's
/// `amd64` spelling returned by [`super::host_arch`]).
pub(crate) fn native_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "x86" => "i686",
        "arm" => "armv7hl",
        "powerpc64" => "ppc64le",
        "s390x" => "s390x",
        "riscv64" => "riscv64",
        other => other,
    }
}

/// apk global options that consume the next argument.
const APK_GLOBAL_ARGS: &[&str] = &[
    "arch",
    "cache-dir",
    "cache-max-age",
    "keys-dir",
    "preupgrade-depends",
    "progress-fd",
    "repositories-file",
    "repository",
    "repository-config",
    "root",
    "timeout",
    "uvol-manager",
    "wait",
];

/// apk global options that take no separate argument. `--cache=no` style
/// inline values are tolerated because the option is still stripped.
const APK_GLOBAL_BOOLS: &[&str] = &[
    "allow-untrusted",
    "cache",
    "cache-packages",
    "cache-predownload",
    "check-certificate",
    "force",
    "force-binary-stdout",
    "force-broken-world",
    "force-missing-repositories",
    "force-no-chroot",
    "force-non-repository",
    "force-old-apk",
    "force-overwrite",
    "force-refresh",
    "help",
    "interactive",
    "legacy-info",
    "logfile",
    "network",
    "preserve-env",
    "pretty-print",
    "print-arch",
    "progress",
    "purge",
    "quiet",
    "root-tmpfs",
    "sync",
    "update-cache",
    "verbose",
    "version",
];

/// Strip apk's global options so the applet sees only its own arguments.
/// Returns the remaining arguments plus the global verbosity delta.
fn apk_globals(args: &[String]) -> (Vec<String>, i32) {
    let mut out = Vec::new();
    let mut verbosity = 0i32;
    let mut index = 0usize;

    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            out.extend_from_slice(&args[index + 1..]);
            break;
        }

        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            if APK_GLOBAL_ARGS.contains(&name) {
                if inline.is_none() && index + 1 < args.len() {
                    index += 1;
                }
            } else if APK_GLOBAL_BOOLS.contains(&name) {
                match name {
                    "verbose" => verbosity += 1,
                    "quiet" => verbosity -= 1,
                    _ => {}
                }
            } else {
                // An applet-specific long option (`--exists`, `--contents`,
                // `--repository` inside `apk add`, …). Keep it for the applet.
                out.push(arg.clone());
            }
            index += 1;
            continue;
        }

        if arg.starts_with('-') && arg.len() > 1 {
            // A short cluster is only stripped when every character is a global
            // flag. A cluster containing any applet flag is passed through and
            // split by the applet's own parser.
            let mut only_globals = true;
            let mut consume_next = false;
            for (position, ch) in arg.char_indices().skip(1) {
                match ch {
                    'v' => verbosity += 1,
                    'q' => verbosity -= 1,
                    'f' | 'i' | 'U' | 'h' => {}
                    'p' | 'X' => {
                        if position + ch.len_utf8() >= arg.len() {
                            consume_next = true;
                        }
                        break;
                    }
                    _ => {
                        only_globals = false;
                        break;
                    }
                }
            }
            if only_globals {
                if consume_next && index + 1 < args.len() {
                    index += 1;
                }
                index += 1;
                continue;
            }
        }

        out.push(arg.clone());
        index += 1;
    }

    (out, verbosity)
}

/// Expand combined applet flags such as `-eL` into `-e`, `-L`. Long options
/// and single-character flags are left untouched.
fn apk_split_short(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for arg in args {
        if arg.starts_with("--") || arg.len() <= 2 || !arg.starts_with('-') {
            out.push(arg.clone());
            continue;
        }
        for ch in arg.chars().skip(1) {
            out.push(format!("-{}", ch));
        }
    }
    out
}

fn apk(ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!(
            "apk-tools 3.0.10 (cit compat), compiled for {}",
            native_arch()
        );
        return 0;
    }
    if args.iter().any(|a| a == "--print-arch") {
        println!("{}", native_arch());
        return 0;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: apk [global options] <command> [arguments]");
        return 0;
    }

    let (rest, verbose) = apk_globals(args);
    let Some(command) = rest.first().map(String::as_str) else {
        eprintln!("apk-tools: no command specified");
        return 1;
    };
    let command_args = &rest[1..];
    let level = (1 + verbose).max(0);

    match command {
        "version" => apk_version_command(command_args),
        "info" => apk_info(ctx, command_args, level),
        "list" => apk_list(ctx, command_args, level),
        "search" => apk_search(ctx, command_args, level),
        "policy" | "audit" | "verify" | "stats" | "dot" | "manifest" => 0,
        "add" | "del" | "fix" | "update" | "upgrade" | "cache" | "fetch" => {
            eprintln!(
                "cit compat: apk {} is handled by CIT; no host transaction performed",
                command
            );
            0
        }
        "help" => {
            println!("usage: apk [global options] <command> [arguments]");
            0
        }
        _ => 0,
    }
}

/// Split an Alpine dependency (`foo>=1.2`, `!bar`, `so:libc.so.6`) into a name
/// and an optional comparison.
fn apk_dep(spec: &str) -> Option<(String, Option<(String, String)>)> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    let spec = spec.strip_prefix('!').unwrap_or(spec);
    let operator_at = spec.find(['<', '>', '=', '~']);
    match operator_at {
        Some(at) => {
            let name = spec[..at].trim();
            if name.is_empty() {
                return None;
            }
            let rest = &spec[at..];
            let op_len = rest
                .bytes()
                .take_while(|byte| matches!(byte, b'<' | b'>' | b'=' | b'~'))
                .count();
            Some((
                name.to_string(),
                Some((rest[..op_len].to_string(), rest[op_len..].to_string())),
            ))
        }
        None => Some((spec.to_string(), None)),
    }
}

fn apk_version_satisfies(installed: &str, op: &str, wanted: &str) -> bool {
    let Some(ordering) = super::version::apk_compare(installed, wanted) else {
        return false;
    };
    use std::cmp::Ordering;
    match op {
        "<" => ordering == Ordering::Less,
        "<=" => ordering != Ordering::Greater,
        "=" | "==" => ordering == Ordering::Equal,
        ">=" => ordering != Ordering::Less,
        ">" => ordering == Ordering::Greater,
        "~" => {
            ordering == Ordering::Equal
                || (installed.starts_with(wanted)
                    && installed[wanted.len()..]
                        .chars()
                        .next()
                        .map(|c| !c.is_ascii_alphanumeric())
                        .unwrap_or(true))
        }
        _ => false,
    }
}

/// Map a stored architecture to the spelling an APK/XBPS/RPM repository uses.
/// CIT's registry records Debian-style names (`amd64`), but Alpine and Void
/// call the same architecture `x86_64`.
fn native_arch_of(arch: &str) -> String {
    match arch {
        "" | "unknown" | "(none)" => native_arch().to_string(),
        "amd64" | "x86_64" => "x86_64".to_string(),
        "i386" | "i486" | "i586" | "i686" | "x86" => "i686".to_string(),
        "arm64" | "aarch64" => "aarch64".to_string(),
        "armhf" | "armv7hl" | "arm" => "armv7hl".to_string(),
        "ppc64el" | "ppc64le" | "powerpc64" => "ppc64le".to_string(),
        other => other.to_string(),
    }
}

/// Resolve an apk `provides` prefix (`so:`, `cmd:`, `pc:`, `path:`) against
/// the files an installed package owns. Alpine triggers regularly test such
/// virtual dependencies with `apk info -e`.
fn apk_virtual_owner<'a>(
    packages: &'a std::collections::BTreeMap<String, super::PkgInfo>,
    name: &str,
) -> Option<&'a super::PkgInfo> {
    let (prefix, value) = name.split_once(':')?;
    if value.is_empty() {
        return None;
    }
    let owns = |file: &str| -> bool {
        match prefix {
            "so" => {
                let base = file.rsplit('/').next().unwrap_or(file);
                base == value || file.ends_with(value)
            }
            "cmd" => {
                file.ends_with(&format!("/bin/{}", value))
                    || file.ends_with(&format!("/sbin/{}", value))
            }
            "pc" => file.ends_with(&format!("/pkgconfig/{}.pc", value)),
            "path" => file == value || file.ends_with(value),
            _ => false,
        }
    };
    packages
        .values()
        .filter(|pkg| pkg.installed())
        .find(|pkg| pkg.files.iter().any(|file| owns(file)))
}

/// Resolve an Alpine dependency specification against installed packages.
fn apk_resolve<'a>(
    packages: &'a std::collections::BTreeMap<String, super::PkgInfo>,
    spec: &str,
) -> Option<&'a super::PkgInfo> {
    let (name, constraint) = apk_dep(spec)?;
    if let Some(pkg) = packages.get(&name).filter(|pkg| pkg.installed()) {
        return match constraint {
            None => Some(pkg),
            Some((op, version)) => {
                if apk_version_satisfies(&pkg.version, &op, &version) {
                    Some(pkg)
                } else {
                    None
                }
            }
        };
    }
    if name.contains(':') {
        return apk_virtual_owner(packages, &name);
    }
    None
}

fn apk_version_command(args: &[String]) -> i32 {
    let mut test = false;
    let mut check = false;
    let mut indexes = false;
    let mut values = Vec::new();
    let args = apk_split_short(args);
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-t" | "--test" => test = true,
            "-c" | "--check" => check = true,
            "-I" | "--indexes" => indexes = true,
            "-a" | "--all" => {}
            "-l" | "--limit" => index += 1,
            value if value.starts_with('-') => {}
            value => values.push(value.to_string()),
        }
        index += 1;
    }

    if test {
        if values.len() != 2 {
            return 1;
        }
        let Some(ordering) = super::version::apk_compare(&values[0], &values[1]) else {
            return 1;
        };
        println!(
            "{}",
            match ordering {
                std::cmp::Ordering::Less => "<",
                std::cmp::Ordering::Equal => "=",
                std::cmp::Ordering::Greater => ">",
            }
        );
        return 0;
    }

    if check {
        let mut errors = 0;
        for value in &values {
            if !super::version::apk_version_valid(value) {
                println!("{}", value);
                errors += 1;
            }
        }
        return errors;
    }

    if indexes {
        return 0;
    }

    // `apk version` without an action compares installed against repository
    // versions. CIT has no cached repository index during hooks, so report the
    // installed set instead of inventing an "available" column.
    println!("{:<39}   Available:", "Installed:");
    0
}

fn apk_who_owns(
    ctx: &Ctx,
    packages: &std::collections::BTreeMap<String, super::PkgInfo>,
    targets: &[String],
    level: i32,
) -> i32 {
    let mut errors = 0;
    let mut owners: Vec<String> = Vec::new();
    for target in targets {
        let path = Path::new(target);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|dir| dir.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let canonical = absolute.canonicalize().unwrap_or_else(|_| absolute.clone());
        let candidates = [
            ctx.logical_path(&absolute.to_string_lossy()),
            ctx.logical_path(&canonical.to_string_lossy()),
            target.clone(),
        ];

        let mut owner = None;
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            if pkg
                .files
                .iter()
                .any(|file| candidates.iter().any(|candidate| candidate == file))
            {
                owner = Some(pkg);
                break;
            }
        }

        match owner {
            Some(pkg) if level >= 1 => {
                println!("{} is owned by {}-{}", target, pkg.name, pkg.version)
            }
            Some(pkg) => {
                if !owners.contains(&pkg.name) {
                    owners.push(pkg.name.clone());
                }
            }
            None => {
                eprintln!("{}: Could not find owner package", target);
                errors += 1;
            }
        }
    }
    for owner in owners {
        println!("{}", owner);
    }
    errors
}

/// Print a single info field using apk's exact layout: a titled block at
/// normal verbosity and `name: value` when `-v` is used.
fn apk_print_blob(pkg: &super::PkgInfo, level: i32, field: &str, value: &str) {
    if level > 1 {
        println!("{}: {}", pkg.name, value);
    } else {
        println!("{}-{} {}:", pkg.name, pkg.version, field);
        println!("{}", value);
        println!();
    }
}

fn apk_print_size(pkg: &super::PkgInfo, level: i32) {
    if level > 1 {
        println!("{}: 0 B", pkg.name);
    } else {
        println!("{}-{} installed size:", pkg.name, pkg.version);
        println!("0 B");
        println!();
    }
}

fn apk_print_dep_array(pkg: &super::PkgInfo, level: i32, label: &str, deps: &[String]) {
    if level == 1 {
        println!("{}-{} {}:", pkg.name, pkg.version, label);
    }
    if level > 1 {
        print!("{}: ", pkg.name);
    }
    for dep in deps {
        if level > 1 {
            print!("{} ", dep);
        } else {
            println!("{}", dep);
        }
    }
    println!();
}

fn apk_provides(pkg: &super::PkgInfo) -> Vec<String> {
    let mut provides = Vec::new();
    for file in &pkg.files {
        let base = file.rsplit('/').next().unwrap_or(file);
        if (file.contains("/lib/") || file.contains("/lib64/"))
            && base.contains(".so")
            && !provides.iter().any(|item| item == base)
        {
            provides.push(format!("so:{}", base));
        } else if (file.starts_with("/usr/bin/") || file.starts_with("/usr/sbin/"))
            && !base.is_empty()
            && !provides.iter().any(|item| item == base)
        {
            provides.push(format!("cmd:{}", base));
        } else if file.contains("/pkgconfig/") && base.ends_with(".pc") {
            let stem = base.trim_end_matches(".pc");
            let item = format!("pc:{}", stem);
            if !provides.iter().any(|existing| existing == &item) {
                provides.push(item);
            }
        }
    }
    provides
}

fn apk_info(ctx: &Ctx, args: &[String], level: i32) -> i32 {
    let packages = package_db(ctx);
    let mut exists = false;
    let mut who_owns = false;
    let mut contents = false;
    let mut depends = false;
    let mut provides = false;
    let mut revdeps = false;
    let mut description = false;
    let mut size = false;
    let mut triggers = false;
    let mut webpage = false;
    let mut license = false;
    let mut replaces = false;
    let mut install_if = false;
    let mut rinstall_if = false;
    let mut all = false;
    let mut targets = Vec::new();

    for arg in &apk_split_short(args) {
        match arg.as_str() {
            "-e" | "--exists" | "--installed" => exists = true,
            "-W" | "--who-owns" => who_owns = true,
            "-L" | "--contents" => contents = true,
            "-R" | "--depends" => depends = true,
            "-P" | "--provides" => provides = true,
            "-r" | "--rdepends" => revdeps = true,
            "-d" | "--description" => description = true,
            "-s" | "--size" => size = true,
            "-t" | "--triggers" => triggers = true,
            "-w" | "--webpage" => webpage = true,
            "-a" | "--all" => all = true,
            "--license" => license = true,
            "--replaces" => replaces = true,
            "--install-if" => install_if = true,
            "--rinstall-if" => rinstall_if = true,
            value if value.starts_with('-') => {}
            value => targets.push(value.to_string()),
        }
    }

    if who_owns {
        return apk_who_owns(ctx, &packages, &targets, level);
    }

    if exists {
        let mut errors = 0;
        for target in &targets {
            match apk_resolve(&packages, target) {
                Some(pkg) => {
                    if level > 0 {
                        print!("{}", pkg.name);
                        if level > 1 {
                            print!("-{}", pkg.version);
                        }
                        if level > 2 {
                            print!(" - {}", pkg.description);
                        }
                        println!();
                    }
                }
                None => errors += 1,
            }
        }
        return errors;
    }

    if targets.is_empty() {
        // `apk info` prints one package per line; `-v` adds the version and a
        // second `-v` the description.
        let level = level.max(1);
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            print!("{}", pkg.name);
            if level > 1 {
                print!("-{}", pkg.version);
            }
            if level > 2 {
                print!(" - {}", pkg.description);
            }
            println!();
        }
        return 0;
    }

    let any_field = contents
        || depends
        || provides
        || revdeps
        || description
        || size
        || triggers
        || webpage
        || license
        || replaces
        || install_if
        || rinstall_if
        || all;
    if !any_field {
        // The default `apk info pkg` output is description, webpage and size.
        description = true;
        webpage = true;
        size = true;
    }
    if all {
        contents = true;
        depends = true;
        provides = true;
        revdeps = true;
        description = true;
        size = true;
        triggers = true;
        webpage = true;
        license = true;
        replaces = true;
        install_if = true;
        rinstall_if = true;
    }

    let mut errors = 0;
    for target in &targets {
        let Some(pkg) = apk_resolve(&packages, target) else {
            errors += 1;
            continue;
        };

        if description {
            apk_print_blob(pkg, level, "description", &pkg.description);
        }
        if webpage {
            // CIT does not retain upstream URLs; an empty value keeps the
            // block structure scripts expect.
            apk_print_blob(pkg, level, "webpage", "");
        }
        if size {
            apk_print_size(pkg, level);
        }
        if depends {
            apk_print_dep_array(pkg, level, "depends on", &pkg.depends);
        }
        if provides {
            apk_print_dep_array(pkg, level, "provides", &apk_provides(pkg));
        }
        if revdeps {
            let reverse: Vec<String> = packages
                .values()
                .filter(|other| {
                    other.installed()
                        && other
                            .depends
                            .iter()
                            .any(|dep| dependency_base(dep) == pkg.name)
                })
                .map(|other| format!("{}-{}", other.name, other.version))
                .collect();
            apk_print_dep_array(pkg, level, "is required by", &reverse);
        }
        if contents {
            if level == 1 {
                println!("{}-{} contains:", pkg.name, pkg.version);
            }
            for file in &pkg.files {
                if level > 1 {
                    println!("{}: {}", pkg.name, file);
                } else {
                    println!("{}", file);
                }
            }
            println!();
        }
        if triggers {
            if level == 1 {
                println!("{}-{} triggers:", pkg.name, pkg.version);
            }
            println!();
        }
        if install_if {
            apk_print_dep_array(pkg, level, "has auto-install rule", &[]);
        }
        if rinstall_if {
            apk_print_dep_array(pkg, level, "affects auto-installation of", &[]);
        }
        if replaces {
            apk_print_dep_array(pkg, level, "replaces", &[]);
        }
        if license {
            apk_print_blob(pkg, level, "license", "");
        }
    }
    errors
}

fn apk_list(ctx: &Ctx, args: &[String], level: i32) -> i32 {
    let packages = package_db(ctx);
    let mut origin = false;
    let mut orphaned = false;
    let mut manifest = false;
    let mut upgradeable = false;
    let mut targets = Vec::new();

    for arg in &apk_split_short(args) {
        match arg.as_str() {
            "-I" | "--installed" | "-a" | "--available" => {}
            "-o" | "--origin" => origin = true,
            "-O" | "--orphaned" => orphaned = true,
            "--manifest" => manifest = true,
            "-u" | "--upgradeable" => upgradeable = true,
            "-d" | "--depends" | "-P" | "--providers" => {}
            value if value.starts_with('-') => {}
            value => targets.push(value.to_string()),
        }
    }
    if upgradeable {
        return 0;
    }

    let installed: Vec<&super::PkgInfo> = packages.values().filter(|pkg| pkg.installed()).collect();

    for pkg in installed {
        if orphaned {
            let needed = packages.values().any(|other| {
                other.installed()
                    && other.name != pkg.name
                    && other
                        .depends
                        .iter()
                        .any(|dep| dependency_base(dep) == pkg.name)
            });
            if pkg.explicit() || needed {
                continue;
            }
        }

        if !targets.is_empty() {
            let pkgver = format!("{}-{}", pkg.name, pkg.version);
            let matched = targets.iter().any(|target| {
                pkgver.contains(target.as_str())
                    || glob_match(target, &pkgver)
                    || target == &pkg.name
            });
            if !matched {
                continue;
            }
        }

        if manifest {
            println!("{} {}", pkg.name, pkg.version);
            continue;
        }
        if origin {
            println!("{}-{}", pkg.origin, pkg.version);
            continue;
        }
        if level <= 0 {
            println!("{}", pkg.name);
            continue;
        }
        let arch = native_arch_of(&pkg.arch);
        let repo = if pkg.origin.is_empty() {
            pkg.name.clone()
        } else {
            pkg.origin.clone()
        };
        println!(
            "{}-{} {} {{{}}} (unknown) [installed]",
            pkg.name, pkg.version, arch, repo
        );
        if level > 1 {
            println!("  {}", pkg.description);
        }
    }
    0
}

fn apk_search(ctx: &Ctx, args: &[String], level: i32) -> i32 {
    let packages = package_db(ctx);
    let mut search_description = false;
    let mut exact = false;
    let mut origin = false;
    let mut rdeps = false;
    let mut targets = Vec::new();

    for arg in &apk_split_short(args) {
        match arg.as_str() {
            "-d" | "--description" => search_description = true,
            "-e" | "-x" | "--exact" => exact = true,
            "-o" | "--origin" => origin = true,
            "-r" | "--rdepends" => rdeps = true,
            "-a" | "--all" | "--has-origin" => {}
            value if value.starts_with('-') => {}
            value => targets.push(value.to_ascii_lowercase()),
        }
    }

    let matches = |pkg: &super::PkgInfo| -> bool {
        if targets.is_empty() {
            return true;
        }
        targets.iter().any(|needle| {
            if exact {
                pkg.name.eq_ignore_ascii_case(needle)
            } else if search_description {
                pkg.name.to_ascii_lowercase().contains(needle)
                    || pkg.description.to_ascii_lowercase().contains(needle)
            } else {
                pkg.name.to_ascii_lowercase().contains(needle)
            }
        })
    };

    for pkg in packages.values().filter(|pkg| pkg.installed()) {
        if rdeps {
            // `apk search -r foo` lists packages requiring foo.
            let wanted = targets.first().cloned().unwrap_or_default();
            if wanted.is_empty() || !pkg.depends.iter().any(|dep| dependency_base(dep) == wanted) {
                continue;
            }
        } else if !matches(pkg) {
            continue;
        }

        if origin {
            print!("{}", pkg.origin);
            if level > 0 {
                print!("-{}", pkg.version);
            }
            println!();
        } else if level > 2 {
            println!("{}-{} - {}", pkg.name, pkg.version, pkg.description);
        } else if level > 1 {
            println!("{}-{}", pkg.name, pkg.version);
        } else {
            println!("{}", pkg.name);
        }
    }
    0
}

// ─────────────────────────────────────────────────────────────────────────────
// XBPS / Void
// ─────────────────────────────────────────────────────────────────────────────

/// Parse a Void `name-version_revision` string using libxbps' exact rules.
struct XbpsPkgver<'a> {
    name: &'a str,
    version: &'a str,
    revision: &'a str,
}

fn xbps_is_revision(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
}

fn xbps_pkgver(pkg: &str) -> Option<XbpsPkgver<'_>> {
    let dash = pkg.rfind('-')?;
    let rest = &pkg[dash + 1..];
    let bytes = rest.as_bytes();
    let mut valid = false;
    for index in 0..bytes.len() {
        if bytes[index] == b'_' {
            break;
        }
        if bytes[index].is_ascii_digit() {
            if let Some(rel) = rest[index + 1..].find('_') {
                if xbps_is_revision(&rest[index + 1 + rel + 1..]) {
                    valid = true;
                }
            }
            break;
        }
    }
    if !valid {
        return None;
    }
    let revision_start = rest.rfind('_').map(|at| at + 1).unwrap_or(rest.len());
    Some(XbpsPkgver {
        name: &pkg[..dash],
        version: rest,
        revision: &rest[revision_start..],
    })
}

/// Split an XBPS pattern (`foo>=1.0`, `foo-[0-9]*`) into its name.
fn xbps_pattern_name(pattern: &str) -> Option<(String, String)> {
    let at = pattern.find(['>', '<', '*', '?', '[', ']'])?;
    if at == 0 {
        return None;
    }
    let name_end = if pattern.as_bytes()[at - 1] == b'-' {
        at - 1
    } else {
        at
    };
    if name_end == 0 {
        return None;
    }
    Some((pattern[..name_end].to_string(), pattern[at..].to_string()))
}

fn xbps_load_installed(ctx: &Ctx) -> std::collections::BTreeMap<String, super::PkgInfo> {
    package_db(ctx)
}

fn xbps_find<'a>(
    packages: &'a std::collections::BTreeMap<String, super::PkgInfo>,
    target: &str,
) -> Option<&'a super::PkgInfo> {
    if let Some(pkg) = packages.get(target).filter(|pkg| pkg.installed()) {
        return Some(pkg);
    }
    if let Some(parsed) = xbps_pkgver(target) {
        if let Some(pkg) = packages.get(parsed.name).filter(|pkg| pkg.installed()) {
            if pkg.version == parsed.version {
                return Some(pkg);
            }
        }
    }
    None
}

fn xbps_query(ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("XBPS 0.59.2 (cit compat)");
        return 0;
    }

    let mut list = false;
    let mut manual = false;
    let mut hold = false;
    let mut repos = false;
    let mut orphans = false;
    let mut show = false;
    let mut files = false;
    let mut deps = false;
    let mut revdeps = false;
    let mut search = false;
    let mut ownedby = false;
    let mut _verbose = false;
    let mut props: Option<String> = None;
    let mut targets: Vec<String> = Vec::new();

    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "-h" | "--help" => {
                println!("usage: xbps-query [options] <mode> [arguments]");
                return 0;
            }
            "-l" | "--list-pkgs" => list = true,
            "-m" | "--list-manual-pkgs" => manual = true,
            "-H" | "--list-hold-pkgs" => hold = true,
            "-L" | "--list-repos" => repos = true,
            "-O" | "--list-orphans" => orphans = true,
            "-S" | "--show" => show = true,
            "-f" | "--files" => files = true,
            "-x" | "--deps" => deps = true,
            "-X" | "--revdeps" => revdeps = true,
            "-s" | "--search" => search = true,
            "-o" | "--ownedby" => ownedby = true,
            "-v" | "--verbose" => _verbose = true,
            "-d"
            | "--debug"
            | "-i"
            | "--ignore-conf-repos"
            | "-M"
            | "--memory-sync"
            | "-R"
            | "--regex"
            | "--fulldeptree"
            | "--staging" => {}
            "-C" | "--config" | "-c" | "--cachedir" | "-r" | "--rootdir" | "--repository" => {
                index += 1
            }
            value if value.starts_with("--property=") => {
                props = Some(value["--property=".len()..].to_string());
                show = true;
            }
            value
                if value.starts_with("--config=")
                    || value.starts_with("--cachedir=")
                    || value.starts_with("--rootdir=")
                    || value.starts_with("--repository=") => {}
            "-p" | "--property" => {
                index += 1;
                props = args.get(index).cloned();
                show = true;
            }
            value if value.starts_with('-') => {}
            value => targets.push(value.to_string()),
        }
        index += 1;
    }

    let packages = xbps_load_installed(ctx);

    if list || manual {
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            if manual && !pkg.explicit() {
                continue;
            }
            if manual {
                // `xbps-query -m` prints bare pkgvers, not the `ii` listing.
                println!("{}-{}", pkg.name, pkg.version);
            } else {
                println!("ii {}-{} {}", pkg.name, pkg.version, pkg.description);
            }
        }
        return 0;
    }
    if hold || repos {
        return 0;
    }
    if orphans {
        for pkg in packages
            .values()
            .filter(|pkg| pkg.installed() && !pkg.explicit())
        {
            let needed = packages.values().any(|other| {
                other.installed()
                    && other.name != pkg.name
                    && other
                        .depends
                        .iter()
                        .any(|dep| dependency_base(dep) == pkg.name)
            });
            if !needed {
                println!("{}-{}", pkg.name, pkg.version);
            }
        }
        return 0;
    }

    let target = targets.first().cloned().unwrap_or_default();

    if ownedby {
        if target.is_empty() {
            eprintln!("xbps-query: missing required argument PKG");
            return 1;
        }
        let mut found = 0;
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            for file in &pkg.files {
                let matches = if file.contains(['*', '?', '[']) {
                    glob_match(file, &target)
                } else {
                    file == &target
                        || file.ends_with(&format!("/{}", target.trim_start_matches('/')))
                };
                if matches {
                    println!("{}-{}: {} (regular file)", pkg.name, pkg.version, file);
                    found += 1;
                }
            }
        }
        return if found == 0 { 1 } else { 0 };
    }

    if search {
        if target.is_empty() {
            return 1;
        }
        let needle = target.to_ascii_lowercase();
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            let pkgver = format!("{}-{}", pkg.name, pkg.version);
            if pkgver.to_ascii_lowercase().contains(&needle)
                || pkg.description.to_ascii_lowercase().contains(&needle)
                || xbps_pattern_match(&pkgver, &target)
            {
                println!("[*] {} {}", pkgver, pkg.description);
            }
        }
        return 0;
    }

    if target.is_empty() {
        eprintln!("xbps-query: missing required argument PKG");
        return 1;
    }

    let Some(pkg) = xbps_find(&packages, &target) else {
        eprintln!("xbps-query: package '{}' not found", target);
        return 1;
    };

    if files {
        for file in &pkg.files {
            println!("{}", file);
        }
        return 0;
    }
    if deps {
        for dep in &pkg.depends {
            println!("{}", dep);
        }
        return 0;
    }
    if revdeps {
        for other in packages.values().filter(|other| other.installed()) {
            if other
                .depends
                .iter()
                .any(|dep| dependency_base(dep) == pkg.name)
            {
                println!("{}-{}", other.name, other.version);
            }
        }
        return 0;
    }

    if let Some(properties) = props {
        for property in properties.split(',') {
            xbps_print_property(pkg, property.trim());
        }
        return 0;
    }

    let _ = show;
    xbps_print_info(pkg);
    0
}

fn xbps_print_property(pkg: &super::PkgInfo, property: &str) {
    match property {
        "pkgver" => println!("{}-{}", pkg.name, pkg.version),
        "pkgname" | "name" => println!("{}", pkg.name),
        "version" => println!("{}", pkg.version),
        "revision" => {
            let revision = pkg
                .version
                .rsplit_once('_')
                .map(|(_, value)| value)
                .unwrap_or("");
            println!("{}", revision);
        }
        "architecture" | "arch" => println!("{}", native_arch()),
        "short_desc" | "description" => println!("{}", pkg.description),
        "state" => println!("installed"),
        "repository" => println!("{}", pkg.origin),
        "automatic-install" | "automatic" => {
            println!("{}", if pkg.explicit() { "no" } else { "yes" })
        }
        "hold" | "repolock" => println!("no"),
        "run_depends" | "depends" => {
            for dep in &pkg.depends {
                println!("{}", dep);
            }
        }
        "files" | "conf_files" => {
            for file in &pkg.files {
                println!("{}", file);
            }
        }
        "provides" => println!("{}-{}", pkg.name, pkg.version),
        _ => {}
    }
}

fn xbps_print_info(pkg: &super::PkgInfo) {
    println!("architecture: {}", native_arch());
    println!("pkgver: {}-{}", pkg.name, pkg.version);
    println!("pkgname: {}", pkg.name);
    println!("short_desc: {}", pkg.description);
    println!("state: installed");
    println!(
        "automatic-install: {}",
        if pkg.explicit() { "no" } else { "yes" }
    );
    println!("repository: {}", pkg.origin);
    if !pkg.depends.is_empty() {
        println!("run_depends:");
        for dep in &pkg.depends {
            println!("\t{}", dep);
        }
    }
}

fn xbps_uhelper(ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("XBPS 0.59.2 (cit compat)");
        return 0;
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("usage: xbps-uhelper [OPTIONS] <mode> [arguments]");
        return 0;
    }

    let mut verbose = false;
    let mut index = 0usize;
    while index < args.len() && args[index].starts_with('-') {
        match args[index].as_str() {
            "-v" | "--verbose" => verbose = true,
            "-d" | "--debug" => {}
            "-C" | "--config" | "-r" | "--rootdir" => index += 1,
            _ => {}
        }
        index += 1;
    }
    let rest = &args[index..];
    let Some(mode) = rest.first().map(String::as_str) else {
        eprintln!("usage: xbps-uhelper [OPTIONS] <mode> [arguments]");
        return 1;
    };
    let values = &rest[1..];

    match mode {
        "cmpver" => {
            if values.len() != 2 {
                eprintln!("usage: xbps-uhelper cmpver <version> <version>");
                return 1;
            }
            let ordering = super::version::xbps_compare(&values[0], &values[1]);
            if verbose {
                eprintln!(
                    "{} {} {}",
                    values[0],
                    match ordering {
                        std::cmp::Ordering::Less => "<",
                        std::cmp::Ordering::Equal => "=",
                        std::cmp::Ordering::Greater => ">",
                    },
                    values[1]
                );
            }
            match ordering {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            }
        }
        "getpkgversion" | "getversion" | "version" | "real-version" => {
            if values.is_empty() {
                return 1;
            }
            let packages = xbps_load_installed(ctx);
            let mut rc = 0;
            for value in values {
                if mode == "version" || mode == "real-version" {
                    match packages.get(value).filter(|pkg| pkg.installed()) {
                        Some(pkg) => println!("{}", pkg.version),
                        None => {
                            eprintln!("Could not find package '{}'", value);
                            rc = 1;
                        }
                    }
                    continue;
                }
                let version = if mode == "getversion" {
                    xbps_pattern_name(value)
                        .map(|(_, version)| version)
                        .or_else(|| xbps_pkgver(value).map(|pkg| pkg.version.to_string()))
                } else {
                    xbps_pkgver(value).map(|pkg| pkg.version.to_string())
                };
                match version {
                    Some(version) => println!("{}", version),
                    None => {
                        eprintln!("Invalid string '{}'", value);
                        rc = 1;
                    }
                }
            }
            rc
        }
        "getpkgname" | "getpkgdepname" | "getname" => {
            if values.is_empty() {
                return 1;
            }
            let mut rc = 0;
            for value in values {
                let name = if mode == "getpkgdepname" {
                    xbps_pattern_name(value).map(|(name, _)| name)
                } else if mode == "getname" {
                    xbps_pattern_name(value)
                        .map(|(name, _)| name)
                        .or_else(|| xbps_pkgver(value).map(|pkg| pkg.name.to_string()))
                } else {
                    xbps_pkgver(value).map(|pkg| pkg.name.to_string())
                };
                match name {
                    Some(name) => println!("{}", name),
                    None => {
                        eprintln!("Invalid string '{}'", value);
                        rc = 1;
                    }
                }
            }
            rc
        }
        "getpkgrevision" => {
            if values.is_empty() {
                return 1;
            }
            let mut rc = 0;
            for value in values {
                match xbps_pkgver(value) {
                    Some(pkg) => println!("{}", pkg.revision),
                    None => rc = 1,
                }
            }
            rc
        }
        "getpkgdepversion" => {
            if values.is_empty() {
                return 1;
            }
            let mut rc = 0;
            for value in values {
                match xbps_pattern_name(value) {
                    Some((_, version)) => println!("{}", version),
                    None => {
                        eprintln!("Invalid string '{}'", value);
                        rc = 1;
                    }
                }
            }
            rc
        }
        "pkgmatch" => {
            if values.len() != 2 {
                return 1;
            }
            // xbps-uhelper(1) documents the deliberately unusual contract:
            // exit 1 when the package matches, 0 when it does not.
            if xbps_pattern_match(&values[0], &values[1]) {
                if verbose {
                    eprintln!("{} matches {}", values[0], values[1]);
                }
                1
            } else {
                if verbose {
                    eprintln!("{} does not match {}", values[0], values[1]);
                }
                0
            }
        }
        "arch" => {
            println!("{}", native_arch());
            0
        }
        "getsystemdir" => {
            println!("/usr/share/xbps.d");
            0
        }
        "binpkgver" => {
            let mut rc = 0;
            for value in values {
                match std::path::Path::new(value)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".xbps"))
                    .and_then(|name| name.rsplit_once('.'))
                    .map(|(pkgver, _)| pkgver)
                    .filter(|pkgver| xbps_pkgver(pkgver).is_some())
                {
                    Some(pkgver) => println!("{}", pkgver),
                    None => rc = 1,
                }
            }
            rc
        }
        "binpkgarch" => {
            let mut rc = 0;
            for value in values {
                match std::path::Path::new(value)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".xbps"))
                    .and_then(|name| name.rsplit_once('.'))
                    .map(|(_, arch)| arch)
                {
                    Some(arch) => println!("{}", arch),
                    None => rc = 1,
                }
            }
            rc
        }
        "digest" | "fetch" => {
            eprintln!("cit compat: xbps-uhelper {} is handled by CIT", mode);
            0
        }
        _ => {
            eprintln!("xbps-uhelper: unknown mode '{}'", mode);
            1
        }
    }
}

fn xbps_pkgdb(_ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("XBPS 0.59.2 (cit compat)");
        return 0;
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("usage: xbps-pkgdb [OPTIONS] [PKGNAME...]");
        return 0;
    }
    // Mode changes and integrity checks are not needed by package hooks. Keep
    // them non-fatal so scripts that probe the database keep running.
    if args.iter().any(|arg| arg == "-m" || arg == "--mode") {
        eprintln!("cit compat: xbps-pkgdb mode changes are managed by CIT");
    }
    0
}

fn xbps_reconfigure(_ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("XBPS 0.59.2 (cit compat)");
        return 0;
    }
    eprintln!("cit compat: xbps-reconfigure is handled by CIT");
    0
}

fn xbps_alternatives(_ctx: &Ctx, args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("XBPS 0.59.2 (cit compat)");
        return 0;
    }
    if args.iter().any(|arg| arg == "-l" || arg == "--list") {
        // Alternatives are not tracked; an empty list is truthful.
        return 0;
    }
    eprintln!("cit compat: xbps-alternatives is handled by CIT");
    0
}

/// Minimal fnmatch(3) implementation for `*`, `?` and bracket expressions.
fn glob_match(pattern: &str, text: &str) -> bool {
    fn inner(pattern: &[u8], text: &[u8]) -> bool {
        if pattern.is_empty() {
            return text.is_empty();
        }
        match pattern[0] {
            b'*' => {
                let rest = &pattern[1..];
                (0..=text.len()).any(|skip| inner(rest, &text[skip..]))
            }
            b'?' => !text.is_empty() && inner(&pattern[1..], &text[1..]),
            b'[' => {
                if text.is_empty() {
                    return false;
                }
                let Some(end) = pattern.iter().skip(1).position(|&byte| byte == b']') else {
                    return pattern[0] == text[0] && inner(&pattern[1..], &text[1..]);
                };
                let end = end + 1;
                let mut matched = false;
                let mut index = 1usize;
                let negate = pattern.get(1) == Some(&b'!') || pattern.get(1) == Some(&b'^');
                if negate {
                    index = 2;
                }
                while index < end {
                    if index + 2 < end && pattern[index + 1] == b'-' {
                        let (low, high) = (pattern[index], pattern[index + 2]);
                        if low <= text[0] && text[0] <= high {
                            matched = true;
                        }
                        index += 3;
                    } else {
                        if pattern[index] == text[0] {
                            matched = true;
                        }
                        index += 1;
                    }
                }
                if matched != negate {
                    inner(&pattern[end + 1..], &text[1..])
                } else {
                    false
                }
            }
            byte => !text.is_empty() && byte == text[0] && inner(&pattern[1..], &text[1..]),
        }
    }
    inner(pattern.as_bytes(), text.as_bytes())
}

/// `dewey_match()` from libxbps: compare the version part of `pkg` against a
/// relational pattern such as `foo>=1.0<2.0`.
fn xbps_dewey_match(pattern: &str, pkg: &str) -> bool {
    let Some(dash) = pkg.rfind('-') else {
        return false;
    };
    let Some(operator_at) = pattern.find(['<', '>']) else {
        return false;
    };
    if operator_at != dash || pkg[..dash] != pattern[..operator_at] {
        return false;
    }
    let version = &pkg[dash + 1..];
    let rest = &pattern[operator_at..];
    let (op, after) = if rest.starts_with("<=") || rest.starts_with(">=") {
        (&rest[..2], &rest[2..])
    } else {
        (&rest[..1], &rest[1..])
    };

    let upper = if op.starts_with('>') {
        after.find('<').map(|at| (&after[at..], &after[..at]))
    } else {
        None
    };

    let matches = |op: &str, wanted: &str| {
        let ordering = super::version::xbps_compare(version, wanted);
        use std::cmp::Ordering;
        match op {
            "<" => ordering == Ordering::Less,
            "<=" => ordering != Ordering::Greater,
            ">" => ordering == Ordering::Greater,
            ">=" => ordering != Ordering::Less,
            "==" | "=" => ordering == Ordering::Equal,
            "!=" => ordering != Ordering::Equal,
            _ => false,
        }
    };

    if let Some((upper_op, upper_version)) = upper {
        if !matches(upper_op, upper_version) {
            return false;
        }
    }
    let lower = upper.map(|(_, lower)| lower).unwrap_or(after);
    matches(op, lower)
}

fn xbps_pattern_match(pkg: &str, pattern: &str) -> bool {
    if pkg == pattern {
        return true;
    }
    if pattern.contains(['<', '>']) {
        return xbps_dewey_match(pattern, pkg);
    }
    if pattern.contains(['*', '?', '[']) {
        return glob_match(pattern, pkg);
    }
    false
}

// ─────────────────────────────────────────────────────────────────────────────
// RPM / dnf / yum / zypper
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct RpmQuery {
    query: bool,
    all: bool,
    info: bool,
    list: bool,
    configs: bool,
    docs: bool,
    requires: bool,
    provides: bool,
    scripts: bool,
    package_file: bool,
    verify: bool,
    format: Option<String>,
    whatprovides: Option<String>,
    whatrequires: Option<String>,
    querytags: bool,
    targets: Vec<String>,
}

impl RpmQuery {
    fn wants_listing(&self) -> bool {
        self.list || self.configs || self.docs
    }
}

fn rpm_parse(args: &[String]) -> (RpmQuery, Vec<(String, String)>, Option<String>) {
    let mut q = RpmQuery::default();
    let mut defines = Vec::new();
    let mut eval = None;
    let mut index = 0usize;

    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "--version" => {
                println!("RPM version 4.19.0 (cit compat)");
                std::process::exit(0);
            }
            "--query" => q.query = true,
            "--all" => q.all = true,
            "--info" => q.info = true,
            "--list" => q.list = true,
            "--configfiles" => q.configs = true,
            "--docfiles" => q.docs = true,
            "--requires" => q.requires = true,
            "--provides" => q.provides = true,
            "--scripts" => q.scripts = true,
            "--querytags" => q.querytags = true,
            "--verify" => q.verify = true,
            "--queryformat" | "--qf" => {
                index += 1;
                q.format = args.get(index).cloned();
            }
            "--whatprovides" => {
                index += 1;
                q.whatprovides = args.get(index).cloned();
            }
            "--whatrequires" => {
                index += 1;
                q.whatrequires = args.get(index).cloned();
            }
            "--eval" | "-E" => {
                let expression = args[index + 1..].join(" ");
                eval = Some(expression);
                break;
            }
            "--define" | "-D" => {
                index += 1;
                if let Some(definition) = args.get(index) {
                    if let Some((name, value)) = definition.split_once(char::is_whitespace) {
                        defines.push((name.to_string(), value.trim().to_string()));
                    }
                }
            }
            value if value.starts_with("--queryformat=") => {
                q.format = Some(value["--queryformat=".len()..].to_string());
            }
            value if value.starts_with("--qf=") => {
                q.format = Some(value["--qf=".len()..].to_string());
            }
            value if value.starts_with("--whatprovides=") => {
                q.whatprovides = Some(value["--whatprovides=".len()..].to_string());
            }
            value if value.starts_with("--whatrequires=") => {
                q.whatrequires = Some(value["--whatrequires=".len()..].to_string());
            }
            value if value.starts_with("--define=") => {
                if let Some((name, value)) =
                    value["--define=".len()..].split_once(char::is_whitespace)
                {
                    defines.push((name.to_string(), value.trim().to_string()));
                }
            }
            value if value.starts_with("--") => {}
            value if value.starts_with('-') && value.len() > 1 => {
                let chars: Vec<char> = value.chars().skip(1).collect();
                for (position, ch) in chars.iter().enumerate() {
                    match ch {
                        'q' => q.query = true,
                        'a' => q.all = true,
                        'i' => q.info = true,
                        'l' => q.list = true,
                        'c' => q.configs = true,
                        'd' => q.docs = true,
                        'R' => q.requires = true,
                        'p' => q.package_file = true,
                        'V' => q.verify = true,
                        'v' => {}
                        'E' => {
                            eval = Some(args[index + 1..].join(" "));
                            index = args.len();
                        }
                        'D' if position + 1 == chars.len() => {
                            index += 1;
                            if let Some(definition) = args.get(index) {
                                if let Some((name, value)) =
                                    definition.split_once(char::is_whitespace)
                                {
                                    defines.push((name.to_string(), value.trim().to_string()));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            value => q.targets.push(value.to_string()),
        }
        index += 1;
    }

    (q, defines, eval)
}

fn rpm(ctx: &Ctx, args: &[String]) -> i32 {
    let (query, defines, eval) = rpm_parse(args);

    if let Some(expression) = eval {
        println!("{}", rpm_expand(&expression, &defines, 0));
        return 0;
    }

    if query.querytags {
        for tag in [
            "NAME",
            "VERSION",
            "RELEASE",
            "EPOCH",
            "ARCH",
            "SUMMARY",
            "DESCRIPTION",
            "LICENSE",
            "URL",
            "INSTALLTIME",
            "SIZE",
            "VENDOR",
            "PACKAGER",
            "SOURCERPM",
            "NEVRA",
            "NVRA",
            "REQUIRES",
            "PROVIDES",
            "FILES",
        ] {
            println!("{}", tag);
        }
        return 0;
    }

    if query.verify {
        return 0;
    }
    if !query.query {
        // Transactions (-i, -U, -F, -e) are owned by CIT.
        return 0;
    }

    if query.package_file {
        let mut rc = 0;
        for target in &query.targets {
            rc |= rpm_query_file(target, &query);
        }
        return rc;
    }

    let packages = package_db(ctx);
    if query.all {
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            rpm_print_package(pkg, &query);
        }
        return 0;
    }

    if let Some(capability) = query.whatprovides.clone() {
        let mut found = false;
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            if pkg.name == capability
                || pkg.files.iter().any(|file| file == &capability)
                || capability.starts_with('/')
                    && pkg.files.iter().any(|file| file.ends_with(&capability))
            {
                rpm_print_package(pkg, &query);
                found = true;
            }
        }
        return if found { 0 } else { 1 };
    }

    if let Some(capability) = query.whatrequires.clone() {
        let base = dependency_base(&capability);
        let mut found = false;
        for pkg in packages.values().filter(|pkg| pkg.installed()) {
            if pkg.depends.iter().any(|dep| dep == &base) {
                rpm_print_package(pkg, &query);
                found = true;
            }
        }
        return if found { 0 } else { 1 };
    }

    if query.targets.is_empty() {
        return 1;
    }

    let mut rc = 0;
    let mut targets = query.targets.clone();
    if query.wants_listing() && targets.iter().any(|target| target.contains('/')) {
        // `rpm -qf` works on paths, while `-ql /path` is not meaningful.
    }
    // A path argument implies the owning-package query (rpm -qf).
    let has_path = targets.iter().any(|target| target.starts_with('/'));
    if has_path {
        for target in &targets {
            let mut found = false;
            for pkg in packages.values().filter(|pkg| pkg.installed()) {
                if pkg.files.iter().any(|file| file == target) {
                    rpm_print_package(pkg, &query);
                    found = true;
                }
            }
            if !found {
                eprintln!("file {} is not owned by any package", target);
                rc = 1;
            }
        }
        return rc;
    }

    targets.sort();
    targets.dedup();
    for target in &targets {
        match rpm_resolve(&packages, target) {
            Some(pkg) => rpm_print_package(pkg, &query),
            None => {
                eprintln!("package {} is not installed", target);
                rc = 1;
            }
        }
    }
    rc
}

fn rpm_resolve<'a>(
    packages: &'a std::collections::BTreeMap<String, super::PkgInfo>,
    target: &str,
) -> Option<&'a super::PkgInfo> {
    if let Some(pkg) = packages.get(target).filter(|pkg| pkg.installed()) {
        return Some(pkg);
    }
    let mut best: Option<&super::PkgInfo> = None;
    for (name, pkg) in packages {
        if !pkg.installed() {
            continue;
        }
        let matches = target == name
            || target
                .strip_prefix(name.as_str())
                .map(|rest| rest.starts_with('-') || rest.starts_with('.'))
                .unwrap_or(false);
        if matches
            && best
                .map(|current| name.len() > current.name.len())
                .unwrap_or(true)
        {
            best = Some(pkg);
        }
    }
    best
}

fn rpm_dependency_string(dependency: &rpm::Dependency) -> String {
    use rpm::DependencyFlags;
    if dependency.version.is_empty() {
        return dependency.name.clone();
    }
    let operator = if dependency.flags.contains(DependencyFlags::LESS) {
        if dependency.flags.contains(DependencyFlags::EQUAL) {
            "<="
        } else {
            "<"
        }
    } else if dependency.flags.contains(DependencyFlags::GREATER) {
        if dependency.flags.contains(DependencyFlags::EQUAL) {
            ">="
        } else {
            ">"
        }
    } else if dependency.flags.contains(DependencyFlags::EQUAL) {
        "="
    } else {
        return dependency.name.clone();
    };
    format!("{} {} {}", dependency.name, operator, dependency.version)
}

fn rpm_evr(version: &str) -> (String, String, String) {
    let (epoch, rest) = match version.split_once(':') {
        Some((epoch, rest)) if epoch.bytes().all(|byte| byte.is_ascii_digit()) => {
            (epoch.to_string(), rest)
        }
        _ => ("0".to_string(), version),
    };
    match rest.rsplit_once('-') {
        Some((version, release)) => (epoch, version.to_string(), release.to_string()),
        None => (epoch, rest.to_string(), String::new()),
    }
}

fn rpm_default_name(pkg: &super::PkgInfo) -> String {
    format!("{}-{}.{}", pkg.name, pkg.version, native_arch_of(&pkg.arch))
}

fn rpm_print_package(pkg: &super::PkgInfo, query: &RpmQuery) {
    if let Some(format) = &query.format {
        // Query formats are emitted verbatim; rpm does not add a newline.
        print!("{}", rpm_format(pkg, format, &[]));
        return;
    }
    if query.info {
        let (epoch, version, release) = rpm_evr(&pkg.version);
        println!("Name        : {}", pkg.name);
        println!("Version     : {}", version);
        if !release.is_empty() {
            println!("Release     : {}", release);
        }
        if epoch != "0" {
            println!("Epoch       : {}", epoch);
        }
        println!("Architecture: {}", native_arch_of(&pkg.arch));
        println!("Group       : Unspecified");
        println!("Size        : 0");
        println!("License     : Unspecified");
        println!("Signature   : (none)");
        println!("Source RPM  : {}-{}.src.rpm", pkg.name, pkg.version);
        println!("Build Date  : Thu Jan  1 00:00:00 1970");
        println!("Build Host  : localhost");
        println!("Relocations : (not relocatable)");
        println!("Packager    : CIT <cit@localhost>");
        println!("Vendor      : CIT");
        println!("URL         : (none)");
        println!("Summary     : {}", pkg.description);
        println!("Description :");
        println!("{}", pkg.description);
        return;
    }
    if query.wants_listing() {
        for file in &pkg.files {
            let include = if query.configs {
                file.starts_with("/etc/")
            } else if query.docs {
                file.starts_with("/usr/share/doc/")
                    || file.starts_with("/usr/share/man/")
                    || file.starts_with("/usr/share/info/")
            } else {
                true
            };
            if include {
                println!("{}", file);
            }
        }
        return;
    }
    if query.requires {
        for dep in &pkg.depends {
            println!("{}", dep);
        }
        return;
    }
    if query.provides {
        println!("{} = {}", pkg.name, pkg.version);
        return;
    }
    if query.scripts {
        // Installed package scriptlets are not retained in the CIT registry.
        return;
    }
    println!("{}", rpm_default_name(pkg));
}

/// Query an RPM file directly (`rpm -qp ...`). This is useful for scripts that
/// inspect a package before installation.
fn rpm_query_file(path: &str, query: &RpmQuery) -> i32 {
    let Ok(package) = rpm::Package::open(path) else {
        eprintln!("error: cannot open {}: not an rpm package", path);
        return 1;
    };
    let metadata = &package.metadata;
    let name = metadata.get_name().unwrap_or("(none)").to_string();
    let version = metadata.get_version().unwrap_or("(none)").to_string();
    let release = metadata.get_release().unwrap_or("").to_string();
    let arch = metadata.get_arch().unwrap_or("(none)").to_string();
    let epoch = metadata.get_epoch().unwrap_or(0);
    let full_version = if release.is_empty() {
        version.clone()
    } else {
        format!("{}-{}", version, release)
    };

    if let Some(format) = &query.format {
        let pkg = super::PkgInfo {
            name: name.clone(),
            version: full_version.clone(),
            arch: arch.clone(),
            description: metadata.get_summary().unwrap_or("").to_string(),
            ..Default::default()
        };
        print!("{}", rpm_format(&pkg, format, &[]));
        return 0;
    }
    if query.info {
        println!("Name        : {}", name);
        println!("Version     : {}", version);
        if !release.is_empty() {
            println!("Release     : {}", release);
        }
        if epoch != 0 {
            println!("Epoch       : {}", epoch);
        }
        println!("Architecture: {}", arch);
        println!(
            "Group       : {}",
            metadata.get_group().unwrap_or("Unspecified")
        );
        println!(
            "Size        : {}",
            metadata.get_installed_size().unwrap_or(0)
        );
        println!(
            "License     : {}",
            metadata.get_license().unwrap_or("(none)")
        );
        println!("Signature   : (none)");
        println!(
            "Source RPM  : {}",
            metadata.get_source_rpm().unwrap_or("(none)")
        );
        println!("Build Date  : {}", metadata.get_build_time().unwrap_or(0));
        println!(
            "Build Host  : {}",
            metadata.get_build_host().unwrap_or("(none)")
        );
        println!(
            "Packager    : {}",
            metadata.get_packager().unwrap_or("(none)")
        );
        println!(
            "Vendor      : {}",
            metadata.get_vendor().unwrap_or("(none)")
        );
        println!("URL         : {}", metadata.get_url().unwrap_or("(none)"));
        println!("Summary     : {}", metadata.get_summary().unwrap_or(""));
        println!("Description :");
        println!("{}", metadata.get_description().unwrap_or(""));
        return 0;
    }
    if query.wants_listing() {
        if let Ok(files) = metadata.get_file_paths() {
            for file in files {
                let path = file.to_string_lossy();
                let include = if query.configs {
                    path.starts_with("/etc/")
                } else if query.docs {
                    path.starts_with("/usr/share/doc/")
                        || path.starts_with("/usr/share/man/")
                        || path.starts_with("/usr/share/info/")
                } else {
                    true
                };
                if include {
                    println!("{}", path);
                }
            }
        }
        return 0;
    }
    if query.requires {
        if let Ok(requires) = metadata.get_requires() {
            for dependency in requires {
                println!("{}", rpm_dependency_string(&dependency));
            }
        }
        return 0;
    }
    if query.provides {
        if let Ok(provides) = metadata.get_provides() {
            for dependency in provides {
                println!("{}", rpm_dependency_string(&dependency));
            }
        }
        return 0;
    }
    if query.scripts {
        let scripts = [
            ("preinstall", metadata.get_pre_install_script()),
            ("postinstall", metadata.get_post_install_script()),
            ("preuninstall", metadata.get_pre_uninstall_script()),
            ("postuninstall", metadata.get_post_uninstall_script()),
            ("pretrans", metadata.get_pre_trans_script()),
            ("posttrans", metadata.get_post_trans_script()),
            ("verify", metadata.get_verify_script()),
        ];
        for (label, script) in scripts {
            if let Ok(script) = script {
                if !script.script.trim().is_empty() {
                    println!("{} scriptlet (using /bin/sh):", label);
                    println!("{}", script.script);
                }
            }
        }
        return 0;
    }
    println!("{}-{}", name, full_version);
    0
}

fn rpm_macro(name: &str, defines: &[(String, String)]) -> Option<String> {
    if let Some((_, value)) = defines.iter().rev().find(|(key, _)| key == name) {
        return Some(value.clone());
    }
    let value = match name {
        "_prefix" => "/usr",
        "_exec_prefix" => "/usr",
        "_bindir" => "/usr/bin",
        "_sbindir" => "/usr/sbin",
        "_libexecdir" => "/usr/libexec",
        "_datadir" => "/usr/share",
        "_datarootdir" => "/usr/share",
        "_sysconfdir" => "/etc",
        "_sharedstatedir" => "/var/lib",
        "_localstatedir" => "/var",
        "_libdir" => {
            if std::env::consts::ARCH == "x86_64" {
                "/usr/lib64"
            } else {
                "/usr/lib"
            }
        }
        "_lib" => {
            if std::env::consts::ARCH == "x86_64" {
                "lib64"
            } else {
                "lib"
            }
        }
        "_includedir" => "/usr/include",
        "_infodir" => "/usr/share/info",
        "_mandir" => "/usr/share/man",
        "_docdir" => "/usr/share/doc",
        "_rundir" => "/run",
        "_unitdir" => "/usr/lib/systemd/system",
        "_userunitdir" => "/usr/lib/systemd/user",
        "_presetdir" => "/usr/lib/systemd/system-preset",
        "_tmpfilesdir" => "/usr/lib/tmpfiles.d",
        "_sysusersdir" => "/usr/lib/sysusers.d",
        "_udevrulesdir" => "/usr/lib/udev/rules.d",
        "_localedir" => "/usr/share/locale",
        "_initddir" => "/etc/rc.d/init.d",
        "_dbpath" => "/var/lib/rpm",
        "_arch" | "_host_cpu" | "_target_cpu" | "_build_cpu" => native_arch(),
        "_os" | "_host_os" | "_target_os" => "linux",
        "_vendor" => "cit",
        "_smp_mflags" | "_smp_build_ncpus" => {
            let count = std::thread::available_parallelism()
                .map(|value| value.get())
                .unwrap_or(1);
            return Some(format!("-j{}", count));
        }
        "dist" | "_dist" => return Some(String::new()),
        _ => return None,
    };
    Some(value.to_string())
}

fn rpm_expand(text: &str, defines: &[(String, String)], depth: usize) -> String {
    if depth > 16 {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;

    while index < text.len() {
        if bytes[index] != b'%' {
            let ch = text[index..].chars().next().unwrap_or('\u{fffd}');
            out.push(ch);
            index += ch.len_utf8();
            continue;
        }
        if index + 1 >= text.len() {
            out.push('%');
            break;
        }
        match bytes[index + 1] {
            b'%' => {
                out.push('%');
                index += 2;
            }
            b'{' => {
                let Some(end) = text[index + 2..].find('}') else {
                    out.push('%');
                    index += 1;
                    continue;
                };
                let name = &text[index + 2..index + 2 + end];
                if let Some(value) = rpm_macro_value(name, defines, depth) {
                    out.push_str(&value);
                } else {
                    out.push_str("%{");
                    out.push_str(name);
                    out.push('}');
                }
                index += 2 + end + 1;
            }
            _ => {
                let start = index + 1;
                let mut end = start;
                while end < text.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end == start {
                    out.push('%');
                    index += 1;
                } else {
                    let name = &text[start..end];
                    if let Some(value) = rpm_macro_value(name, defines, depth) {
                        out.push_str(&value);
                    } else {
                        out.push('%');
                        out.push_str(name);
                    }
                    index = end;
                }
            }
        }
    }
    out
}

fn rpm_macro_value(name: &str, defines: &[(String, String)], depth: usize) -> Option<String> {
    // `%{!?name:value}` / `%{?name:value}` conditionals.
    if let Some(rest) = name.strip_prefix("!?") {
        let (key, fallback) = rest.split_once(':').unwrap_or((rest, ""));
        if rpm_macro(key, defines).is_none() {
            return Some(rpm_expand(fallback, defines, depth + 1));
        }
        return Some(String::new());
    }
    if let Some(rest) = name.strip_prefix('?') {
        let (key, fallback) = rest.split_once(':').unwrap_or((rest, ""));
        if rpm_macro(key, defines).is_some() {
            if fallback.is_empty() {
                return Some(String::new());
            }
            return Some(rpm_expand(fallback, defines, depth + 1));
        }
        return Some(String::new());
    }
    rpm_macro(name, defines).map(|value| rpm_expand(&value, defines, depth + 1))
}

fn rpm_format(pkg: &super::PkgInfo, format: &str, extra: &[(String, String)]) -> String {
    let (epoch, version, release) = rpm_evr(&pkg.version);
    let tag = |name: &str| -> Option<String> {
        let upper = name.to_ascii_uppercase();
        Some(match upper.as_str() {
            "NAME" => pkg.name.clone(),
            "VERSION" => version.clone(),
            "RELEASE" => release.clone(),
            "EPOCH" => epoch.clone(),
            "ARCH" => native_arch_of(&pkg.arch),
            "SUMMARY" => pkg.description.clone(),
            "DESCRIPTION" => pkg.description.clone(),
            "LICENSE" => String::new(),
            "URL" => String::new(),
            "VENDOR" => "CIT".to_string(),
            "PACKAGER" => "CIT <cit@localhost>".to_string(),
            "SOURCERPM" => format!("{}-{}.src.rpm", pkg.name, pkg.version),
            "INSTALLTIME" => "0".to_string(),
            "SIZE" => "0".to_string(),
            "NEVRA" => {
                if release.is_empty() {
                    format!("{}-{}.{}", pkg.name, version, native_arch_of(&pkg.arch))
                } else {
                    format!(
                        "{}-{}-{}.{}",
                        pkg.name,
                        version,
                        release,
                        native_arch_of(&pkg.arch)
                    )
                }
            }
            "NVRA" => {
                if release.is_empty() {
                    format!("{}-{}.{}", pkg.name, version, native_arch_of(&pkg.arch))
                } else {
                    format!(
                        "{}-{}-{}.{}",
                        pkg.name,
                        version,
                        release,
                        native_arch_of(&pkg.arch)
                    )
                }
            }
            "NVR" | "NV" => {
                if release.is_empty() {
                    format!("{}-{}", pkg.name, version)
                } else {
                    format!("{}-{}-{}", pkg.name, version, release)
                }
            }
            "REQUIRES" => pkg.depends.join(" "),
            "PROVIDES" => format!("{} = {}", pkg.name, pkg.version),
            "FILES" => pkg.files.join(" "),
            _ => return None,
        })
    };

    let mut out = String::new();
    let bytes = format.as_bytes();
    let mut index = 0usize;
    let defines: Vec<(String, String)> = extra.to_vec();
    while index < format.len() {
        if bytes[index] == b'\\' && index + 1 < format.len() {
            out.push(match bytes[index + 1] {
                b'n' => '\n',
                b't' => '\t',
                b'r' => '\r',
                other => other as char,
            });
            index += 2;
            continue;
        }
        if bytes[index] == b'%' && format[index..].starts_with("%{") {
            if let Some(end) = format[index + 2..].find('}') {
                let name = &format[index + 2..index + 2 + end];
                match tag(name) {
                    Some(value) => out.push_str(&value),
                    None => {
                        if let Some(value) = rpm_macro(name, &defines) {
                            out.push_str(&rpm_expand(&value, &defines, 0));
                        } else {
                            out.push_str("(none)");
                        }
                    }
                }
                index += 2 + end + 1;
                continue;
            }
        }
        let ch = format[index..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn dnf_like(tool: &str, args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        match tool {
            "zypper" => println!("zypper 1.14.68 (cit compat)"),
            "yum" => println!("yum version 4.19.0 (cit compat)"),
            _ => println!("dnf version 4.19.0 (cit compat)"),
        }
        return 0;
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!(
            "usage: {} [options] <command> [package...]  (CIT compatibility layer)",
            tool
        );
        return 0;
    }

    let command = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("");

    match command {
        "" | "list" | "info" | "search" | "provides" | "whatprovides" | "repolist" | "history"
        | "repoquery" | "deplist" | "check-update" | "clean" | "makecache" | "config-manager" => 0,
        "install" | "reinstall" | "remove" | "erase" | "upgrade" | "update" | "distro-sync"
        | "autoremove" | "groupinstall" | "groupremove" | "swap" | "downgrade" | "mark"
        | "addrepo" | "removerepo" | "refresh" => {
            eprintln!(
                "cit compat: {} {} is handled by CIT; no host transaction performed",
                tool, command
            );
            0
        }
        _ => 0,
    }
}

fn account_tool(ctx: &Ctx, tool: &str, args: &[String]) -> i32 {
    if ctx.root_env().is_some() {
        // Never mutate the host's account database for a tier install.
        return 0;
    }
    if let Some(real) = find_real(ctx, tool) {
        return run(&real, args);
    }
    // Creating users requires root on the live host. A silent success keeps
    // the rest of the maintainer script usable; follow-up `getent` checks will
    // still report the truth.
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ischroot_version_is_supported() {
        assert_eq!(ischroot(&["--version".to_string()]), 0);
    }

    #[test]
    fn dependency_expressions_reduce_to_names() {
        assert_eq!(dependency_base("glibc>=2.38"), "glibc");
        assert_eq!(dependency_base("libfoo=1:2.0-1"), "libfoo");
        assert_eq!(dependency_base("python3:any"), "python3");
        assert_eq!(dependency_base("libc6 (>= 2.34)"), "libc6");
    }

    #[test]
    fn pacman_conf_reports_the_scoped_root() {
        assert_eq!(
            pacman_conf_value("RootDir", "/citadel/t4/me/").as_deref(),
            Some("/citadel/t4/me/")
        );
        assert_eq!(
            pacman_conf_value("DBPath", "/citadel/t4/me/").as_deref(),
            Some("/citadel/t4/me/var/lib/pacman/")
        );
        assert_eq!(pacman_conf_value("NoSuchDirective", "/"), None);
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn apk_globals_strip_globals_but_keep_applet_options() {
        let (rest, verbosity) = apk_globals(&strings(&[
            "--root",
            "/tmp/root",
            "-v",
            "info",
            "--exists",
            "-L",
            "foo",
        ]));
        assert_eq!(rest, strings(&["info", "--exists", "-L", "foo"]));
        assert_eq!(verbosity, 1);

        let (rest, verbosity) = apk_globals(&strings(&["-X", "repo", "-q", "add", "pkg"]));
        assert_eq!(rest, strings(&["add", "pkg"]));
        assert_eq!(verbosity, -1);
    }

    #[test]
    fn apk_short_clusters_are_expanded() {
        assert_eq!(
            apk_split_short(&strings(&["-eL", "--installed", "-x", "-v"])),
            strings(&["-e", "-L", "--installed", "-x", "-v"])
        );
    }

    #[test]
    fn apk_dependency_parsing_and_matching() {
        assert_eq!(
            apk_dep("foo>=1.2"),
            Some((
                "foo".to_string(),
                Some((">=".to_string(), "1.2".to_string()))
            ))
        );
        assert!(apk_version_satisfies("1.2.3", ">=", "1.2"));
        assert!(apk_version_satisfies("1.2.3", "~", "1.2.3"));
        assert!(!apk_version_satisfies("1.2.3", "<", "1.2"));
        assert!(!apk_version_satisfies("nonsense_", ">=", "1.0"));
    }

    #[test]
    fn xbps_pkgver_and_patterns_follow_libxbps() {
        let pkg = xbps_pkgver("foo-1.2.3_1").expect("valid pkgver");
        assert_eq!(pkg.name, "foo");
        assert_eq!(pkg.version, "1.2.3_1");
        assert_eq!(pkg.revision, "1");
        assert!(xbps_pkgver("foo").is_none());
        assert!(xbps_pkgver("foo-1.0").is_none());

        // Hyphens inside the package name and multi-part revisions are kept.
        let pkg = xbps_pkgver("perl-Digest-1.17_01_1").expect("hyphenated name");
        assert_eq!(pkg.name, "perl-Digest");
        assert_eq!(pkg.version, "1.17_01_1");
        assert_eq!(pkg.revision, "1");
        let pkg = xbps_pkgver("foo-1.0_1_2").expect("underscored revision");
        assert_eq!(pkg.revision, "2");

        // The version must contain a digit followed by a numeric revision.
        assert!(xbps_pkgver("foo-1_").is_none());
        assert!(xbps_pkgver("foo-_1").is_none());
        assert!(xbps_pkgver("foo-1.0_1.2").is_none());
        assert!(xbps_pkgver("foo-alpha_1").is_none());
        assert_eq!(
            xbps_pattern_name("foo>=1.2"),
            Some(("foo".to_string(), ">=1.2".to_string()))
        );
        assert_eq!(
            xbps_pattern_name("foo-[0-9]*"),
            Some(("foo".to_string(), "[0-9]*".to_string()))
        );
        assert_eq!(xbps_pattern_name("plain"), None);
    }

    #[test]
    fn apk_virtual_provides_are_derived_from_owned_files() {
        let mut packages = std::collections::BTreeMap::new();
        packages.insert(
            "glib".to_string(),
            super::super::PkgInfo {
                name: "glib".to_string(),
                version: "2.80.0-r0".to_string(),
                status: "installed".to_string(),
                files: vec![
                    "/usr/lib/libglib-2.0.so.0.8000.0".to_string(),
                    "/usr/lib/pkgconfig/glib-2.0.pc".to_string(),
                    "/usr/bin/glib-compile-schemas".to_string(),
                ],
                ..Default::default()
            },
        );

        for spec in [
            "so:libglib-2.0.so.0.8000.0",
            "cmd:glib-compile-schemas",
            "pc:glib-2.0",
            "path:/usr/bin/glib-compile-schemas",
        ] {
            assert_eq!(
                apk_virtual_owner(&packages, spec).map(|pkg| pkg.name.as_str()),
                Some("glib"),
                "{spec} should resolve"
            );
        }
        assert!(apk_virtual_owner(&packages, "so:libmissing.so.1").is_none());
        assert!(apk_virtual_owner(&packages, "vendor:anything").is_none());
        assert!(apk_virtual_owner(&packages, "not-a-virtual").is_none());

        assert_eq!(
            apk_resolve(&packages, "glib>=2.0").map(|pkg| pkg.name.as_str()),
            Some("glib")
        );
        assert!(apk_resolve(&packages, "glib>=3.0").is_none());
        assert_eq!(
            apk_resolve(&packages, "cmd:glib-compile-schemas").map(|pkg| pkg.name.as_str()),
            Some("glib")
        );
    }

    #[test]
    fn native_arch_maps_debian_names() {
        assert_eq!(native_arch_of("amd64"), "x86_64");
        assert_eq!(native_arch_of("arm64"), "aarch64");
        assert_eq!(native_arch_of("i386"), "i686");
        assert_eq!(native_arch_of("x86_64"), "x86_64");
        assert_eq!(native_arch_of(""), native_arch());
    }

    #[test]
    fn rpm_evr_splits_epoch_version_release() {
        assert_eq!(
            rpm_evr("1:2.3-4"),
            ("1".to_string(), "2.3".to_string(), "4".to_string())
        );
        assert_eq!(
            rpm_evr("2.3"),
            ("0".to_string(), "2.3".to_string(), String::new())
        );
    }

    #[test]
    fn rpm_macros_expand_common_paths() {
        assert_eq!(rpm_macro("_prefix", &[]).as_deref(), Some("/usr"));
        assert_eq!(rpm_macro("_dbpath", &[]).as_deref(), Some("/var/lib/rpm"));
        assert_eq!(rpm_expand("%{_prefix}/bin", &[], 0), "/usr/bin");
        assert_eq!(rpm_expand("%{!?with_x:default}", &[], 0), "default");
        assert_eq!(rpm_expand("%_arch", &[], 0), native_arch());
        assert_eq!(
            rpm_expand(
                "%{?with_x:on}",
                &[("with_x".to_string(), "1".to_string())],
                0
            ),
            "on"
        );
    }
}
