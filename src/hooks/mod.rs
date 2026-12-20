//! Package hooks ("scriptlets") for every supported package format.
//!
//! CIT understands six lifecycle phases:
//!
//! | phase         | when it runs                                          |
//! |---------------|-------------------------------------------------------|
//! | pre-install   | before a package's files are unpacked                 |
//! | post-install  | after a package is fully installed                     |
//! | pre-upgrade   | before an installed version is replaced                |
//! | post-upgrade  | after the replacement is complete                      |
//! | pre-remove    | before a package's files are deleted                   |
//! | post-remove   | after the package directory is gone                    |
//!
//! Hooks are discovered from the native metadata of each supported format:
//!
//! * `.citpkg`   — `hooks/<phase>.sh` inside the archive
//! * Arch       — `.INSTALL` (`pre_install`, `post_install`, `pre_upgrade`, …),
//!   plus declarative `usr/share/libalpm/hooks/*.hook` actions
//! * Debian     — `preinst`, `postinst`, `prerm`, `postrm` maintainer scripts
//! * Alpine     — `.pre-install`, `.post-install`, `.pre-deinstall`, …
//! * Void/XBPS  — `INSTALL` / `REMOVE` scripts (invoked with `pre`/`post`)
//! * RPM        — `%pre`, `%post`, `%preun`, `%postun` scriptlets
//!
//! Discovered hooks are copied into `<install_dir>/.cit/hooks.toml` at install
//! time so remove/upgrade can run them later, long after the archive is gone.
//!
//! Hook output is streamed to the user, indented and labelled, and the exit
//! status is honoured: a failing `pre-*` hook aborts the transaction, while a
//! failing `post-*` hook is reported but does not discard a good install.

use crate::config::Config;
use crate::repo::Package;

mod alpm;
use colored::*;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PHASES: [&str; 6] = [
    "pre-install",
    "post-install",
    "pre-upgrade",
    "post-upgrade",
    "pre-remove",
    "post-remove",
];

const DEFAULT_SHELL: &str = "/bin/sh";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Hook {
    /// One of [`PHASES`].
    pub phase: String,
    /// Interpreter + fixed arguments. Defaults to `/bin/sh`.
    #[serde(default)]
    pub program: Vec<String>,
    /// Hook body. Written to a temporary file and executed.
    pub script: String,
    /// Extra arguments appended after the script path.
    #[serde(default)]
    pub args: Vec<String>,
    /// Human-readable origin, e.g. `arch .INSTALL`, `deb postinst`.
    #[serde(default)]
    pub origin: String,
    /// Debian `templates` file shipped with the package, used by the built-in
    /// debconf replacement. Only present on maintainer-script hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub templates: Option<String>,
    /// The script manipulates absolute host paths through binaries that do not
    /// honour a root prefix (for example Alpine `.trigger` helpers). Such a
    /// hook is only safe on the live root, so tier installs skip it.
    #[serde(default)]
    pub live_root_only: bool,
}

impl Hook {
    pub(crate) fn shell(phase: &str, script: String, origin: &str) -> Self {
        // Honour the script's shebang when it names an interpreter that exists
        // (some Debian maintainer scripts are Perl, bash, etc.). Fall back to
        // POSIX sh otherwise.
        let program = script
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("#!"))
            .map(|line| {
                line.split_whitespace()
                    .map(|part| part.to_string())
                    .collect::<Vec<String>>()
            })
            .filter(|parts| {
                parts
                    .first()
                    .map(|p| Path::new(p).exists())
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| vec![DEFAULT_SHELL.to_string()]);

        Self {
            phase: phase.to_string(),
            program,
            script,
            args: Vec::new(),
            origin: origin.to_string(),
            templates: None,
            live_root_only: false,
        }
    }
}

/// Everything a hook may need to know about the transaction.
pub struct HookContext<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub repo: &'a str,
    pub tier: u8,
    pub install_dir: &'a Path,
    pub old_version: Option<&'a str>,
    /// True for `--alt` installs, which act on the live filesystem instead of
    /// a scoped package tree.
    pub alt: bool,
}

impl<'a> HookContext<'a> {
    pub fn new(
        name: &'a str,
        version: &'a str,
        repo: &'a str,
        tier: u8,
        install_dir: &'a Path,
    ) -> Self {
        Self {
            name,
            version,
            repo,
            tier,
            install_dir,
            old_version: None,
            alt: false,
        }
    }

    pub fn upgrading(mut self, old_version: &'a str) -> Self {
        self.old_version = Some(old_version);
        self
    }

    pub fn alt(mut self, alt: bool) -> Self {
        self.alt = alt;
        self
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Discovery
// ─────────────────────────────────────────────────────────────────────────────

/// Collect every hook a package ships, across all lifecycle phases.
///
/// Discovery is best-effort: a package with unreadable metadata simply yields
/// no hooks instead of failing the install.
pub fn discover(pkg: &Package, pkg_path: &Path) -> Vec<Hook> {
    if pkg.repo == "citadel/core" {
        return discover_citpkg(pkg_path);
    }

    let config = Config::load();
    let repo_type = config
        .repos
        .iter()
        .find(|r| r.name == pkg.repo)
        .map(|r| r.repo_type.as_str())
        .unwrap_or("");

    match repo_type {
        "arch" => discover_arch(pkg_path),
        "deb" => discover_deb(pkg_path),
        "apk" => discover_apk(pkg_path),
        "xbps" => discover_xbps(pkg_path),
        "rpm" => discover_rpm(pkg_path),
        _ => Vec::new(),
    }
}

/// Declarative `libalpm` hooks shipped by Arch packages.
///
/// pacman evaluates `usr/share/libalpm/hooks/*.hook` after a transaction. The
/// hooks are declarative rather than per-package scripts: their triggers match
/// package names or file paths, and they are provided by packages other than
/// the one being installed. Returns only hooks that match this transaction.
#[allow(clippy::too_many_arguments)]
pub fn alpm_hooks(
    pkg: &Package,
    repo_type: &str,
    pkg_path: &Path,
    install_dir: &Path,
    alt: bool,
    upgrading: bool,
) -> Vec<Hook> {
    if repo_type != "arch" {
        return Vec::new();
    }
    alpm::hooks_for_transaction(&pkg.name, pkg_path, install_dir, alt, upgrading)
}

/// `.citpkg` hooks live in the archive's `hooks/` directory, named after the
/// phase (`hooks/post-install.sh`).
pub fn discover_citpkg(pkg_path: &Path) -> Vec<Hook> {
    let mut hooks = Vec::new();
    let Ok(file) = fs::File::open(pkg_path) else {
        return hooks;
    };
    let Ok(zstd) = zstd::Decoder::new(file) else {
        return hooks;
    };
    let mut archive = tar::Archive::new(zstd);
    let Ok(entries) = archive.entries() else {
        return hooks;
    };

    for entry in entries.flatten() {
        let Ok(path) = entry.path() else { continue };
        let path = path.to_path_buf();
        if !path.starts_with("hooks") || path.is_dir() {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !PHASES.contains(&stem) {
            continue;
        }
        let mut script = String::new();
        let mut entry = entry;
        if std::io::Read::read_to_string(&mut entry, &mut script).is_err() {
            continue;
        }
        if script.trim().is_empty() {
            continue;
        }
        hooks.push(Hook::shell(
            stem,
            script,
            &format!("citpkg {}", path.display()),
        ));
    }
    hooks
}

fn discover_arch(pkg_path: &Path) -> Vec<Hook> {
    let Some(install) = tar_member(pkg_path, ".INSTALL") else {
        return Vec::new();
    };
    if install.trim().is_empty() {
        return Vec::new();
    }

    let functions = [
        ("pre-install", "pre_install"),
        ("post-install", "post_install"),
        ("pre-upgrade", "pre_upgrade"),
        ("post-upgrade", "post_upgrade"),
        ("pre-remove", "pre_remove"),
        ("post-remove", "post_remove"),
    ];

    let mut hooks = Vec::new();
    for (phase, func) in functions {
        if !install.contains(func) {
            continue;
        }
        // pacman passes the new version, and for upgrades the old version too.
        // `$CIT_OLD_VERSION` is unset during a plain install, so it expands empty.
        let arg_expr = if phase.ends_with("upgrade") {
            "\"$CIT_PKG_VERSION\" \"$CIT_OLD_VERSION\""
        } else {
            "\"$CIT_PKG_VERSION\""
        };
        let script = format!(
            "# Arch .INSTALL scriptlet\n{}\n\
             if command -v {func} >/dev/null 2>&1; then {func} {args}; fi\n",
            install,
            func = func,
            args = arg_expr
        );
        let mut hook = Hook::shell(phase, script, "arch .INSTALL");
        // pacman sources `.INSTALL` with bash; prefer it when available, while
        // remaining usable on minimal musl systems that only ship /bin/sh.
        if Path::new("/bin/bash").exists() {
            hook.program = vec!["/bin/bash".to_string()];
        }
        hooks.push(hook);
    }
    hooks
}

fn discover_apk(pkg_path: &Path) -> Vec<Hook> {
    let members = [
        (".pre-install", "pre-install"),
        (".post-install", "post-install"),
        (".pre-upgrade", "pre-upgrade"),
        (".post-upgrade", "post-upgrade"),
        (".pre-deinstall", "pre-remove"),
        (".post-deinstall", "post-remove"),
    ];

    let mut hooks = Vec::new();
    for (member, phase) in members {
        if let Some(script) = tar_member(pkg_path, member) {
            if !script.trim().is_empty() {
                hooks.push(Hook::shell(phase, script, &format!("apk {}", member)));
            }
        }
    }

    // Alpine runs `.trigger` scripts after an install/upgrade transaction.
    // Trigger helpers commonly write to absolute paths such as `/etc/ssl`,
    // so they only make sense on a live root (`--alt`).
    for member in tar_members(pkg_path)
        .into_iter()
        .filter(|name| name.ends_with(".trigger"))
    {
        if let Some(script) = tar_member(pkg_path, &member) {
            if !script.trim().is_empty() {
                let mut hook = Hook::shell("post-install", script, &format!("apk {}", member));
                hook.live_root_only = true;
                hooks.push(hook);
            }
        }
    }
    hooks
}

/// List the top-level members of a package archive.
fn tar_members(pkg_path: &Path) -> Vec<String> {
    let Ok(output) = Command::new("tar")
        .arg("--ignore-zeros")
        .arg("-tf")
        .arg(pkg_path)
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.trim_start_matches("./").to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

fn discover_xbps(pkg_path: &Path) -> Vec<Hook> {
    let mut hooks = Vec::new();

    if let Some(script) = tar_member(pkg_path, "INSTALL") {
        if !script.trim().is_empty() {
            // XBPS calls INSTALL with `pre`/`post` and exposes the package
            // identity through environment variables (set by the runner).
            for (phase, action) in [
                ("pre-install", "pre"),
                ("post-install", "post"),
                ("pre-upgrade", "pre"),
                ("post-upgrade", "post"),
            ] {
                let mut hook = Hook::shell(phase, script.clone(), "xbps INSTALL");
                hook.args = vec![action.to_string()];
                hooks.push(hook);
            }
        }
    }

    if let Some(script) = tar_member(pkg_path, "REMOVE") {
        if !script.trim().is_empty() {
            for (phase, action) in [("pre-remove", "pre"), ("post-remove", "post")] {
                let mut hook = Hook::shell(phase, script.clone(), "xbps REMOVE");
                hook.args = vec![action.to_string()];
                hooks.push(hook);
            }
        }
    }

    hooks
}

fn discover_deb(pkg_path: &Path) -> Vec<Hook> {
    let Some(control) = deb_control_dir(pkg_path) else {
        return Vec::new();
    };

    let templates = fs::read_to_string(control.join("templates"))
        .ok()
        .filter(|text| !text.trim().is_empty());

    // Debian packages that use debconf split their setup between `config`
    // (which records answers) and `postinst` (which consumes them). Run the
    // config script first, in noninteractive mode, so postinst sees template
    // defaults instead of a completely empty debconf database.
    let mut hooks = Vec::new();
    if let Ok(config) = fs::read_to_string(control.join("config")) {
        if !config.trim().is_empty() {
            for (phase, action) in [("post-install", "configure"), ("post-upgrade", "configure")] {
                let mut hook = Hook::shell(phase, config.clone(), "deb config");
                hook.args = vec![action.to_string()];
                hook.templates = templates.clone();
                hooks.push(hook);
            }
        }
    }

    // Maintainer scripts are directly executable shell scripts. The action
    // (`install`, `configure`, `remove`) is passed as the first argument.
    let spec = [
        (
            "preinst",
            "pre-install",
            "install",
            Some("pre-upgrade"),
            "upgrade",
        ),
        (
            "postinst",
            "post-install",
            "configure",
            Some("post-upgrade"),
            "configure",
        ),
        ("prerm", "pre-remove", "remove", None, ""),
        ("postrm", "post-remove", "remove", None, ""),
    ];

    for (member, phase, action, upgrade_phase, upgrade_action) in spec {
        let Ok(script) = fs::read_to_string(control.join(member)) else {
            continue;
        };
        if script.trim().is_empty() {
            continue;
        }
        let mut hook = Hook::shell(phase, script.clone(), &format!("deb {}", member));
        hook.args = vec![action.to_string()];
        hook.templates = templates.clone();
        hooks.push(hook);

        // Upgrades reuse the install maintainer scripts, exactly like dpkg:
        // the new `preinst`/`postinst` run with `upgrade`/`configure` and
        // the runner appends the previous version.
        if let Some(up_phase) = upgrade_phase {
            let mut up = Hook::shell(up_phase, script, &format!("deb {}", member));
            up.args = vec![upgrade_action.to_string()];
            up.templates = templates.clone();
            hooks.push(up);
        }
    }

    let _ = fs::remove_dir_all(&control);
    hooks
}

fn discover_rpm(pkg_path: &Path) -> Vec<Hook> {
    let Ok(package) = rpm::Package::open(pkg_path) else {
        return Vec::new();
    };

    // RPM has no separate upgrade scriptlets: `%pre`/`%post` also run on
    // upgrade (with the previous version's `%preun`/`%postun` in between).
    // `$1` is the number of installed versions after the transaction.
    let scripts = [
        (
            "pre-install",
            package.metadata.get_pre_install_script(),
            "1",
        ),
        (
            "post-install",
            package.metadata.get_post_install_script(),
            "1",
        ),
        (
            "pre-upgrade",
            package.metadata.get_pre_install_script(),
            "2",
        ),
        (
            "post-upgrade",
            package.metadata.get_post_install_script(),
            "1",
        ),
        (
            "pre-remove",
            package.metadata.get_pre_uninstall_script(),
            "1",
        ),
        (
            "post-remove",
            package.metadata.get_post_uninstall_script(),
            "0",
        ),
    ];

    let mut hooks = Vec::new();
    for (phase, scriptlet, arg) in scripts {
        let Ok(scriptlet) = scriptlet else { continue };
        if scriptlet.script.trim().is_empty() {
            continue;
        }
        // Embedded interpreters such as `%pre -p <lua>` cannot be executed
        // without linking a Lua runtime. Skipping is safer than aborting an
        // otherwise valid install.
        if scriptlet
            .program
            .as_ref()
            .and_then(|program| program.first())
            .map(|program| program.starts_with('<'))
            .unwrap_or(false)
        {
            eprintln!(
                "  {} embedded scriptlet interpreter in {} is not supported; skipping",
                "\u{26a0}".yellow().bold(),
                phase
            );
            continue;
        }
        let program = scriptlet
            .program
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| vec![DEFAULT_SHELL.to_string()]);
        hooks.push(Hook {
            phase: phase.to_string(),
            program,
            script: scriptlet.script,
            args: vec![arg.to_string()],
            origin: "rpm scriptlet".to_string(),
            templates: None,
            live_root_only: false,
        });
    }
    hooks
}

// ─────────────────────────────────────────────────────────────────────────────
// Running
// ─────────────────────────────────────────────────────────────────────────────

/// Run every hook for `phase`.
///
/// Returns `Ok` when all hooks succeeded (or none were present) and `Err` with
/// a summary when at least one hook failed.
pub fn run_phase(phase: &str, hooks: &[Hook], ctx: &HookContext<'_>) -> Result<(), String> {
    run_phase_inner(phase, hooks, ctx, false)
}

/// Like [`run_phase`], but suppresses successful hook output. Used by the
/// normal `cit install` transaction so package scriptlets do not flood the
/// progress output; failures are still reported by the caller.
pub fn run_phase_quiet(phase: &str, hooks: &[Hook], ctx: &HookContext<'_>) -> Result<(), String> {
    run_phase_inner(phase, hooks, ctx, true)
}

fn run_phase_inner(
    phase: &str,
    hooks: &[Hook],
    ctx: &HookContext<'_>,
    quiet: bool,
) -> Result<(), String> {
    let selected: Vec<&Hook> = hooks.iter().filter(|h| h.phase == phase).collect();
    if selected.is_empty() {
        return Ok(());
    }

    // CIT installs packages in parallel; package hooks often mutate global
    // state (icon caches, ldconfig, systemd). Run one phase at a time so they
    // cannot race each other and their output stays readable.
    static HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    if !quiet {
        println!();
        println!(
            "{}",
            format!(
                ":: Running {} hooks for {} ({})...",
                phase,
                ctx.name,
                selected.len()
            )
            .bold()
        );
    }

    let mut failures = Vec::new();
    for hook in &selected {
        if !quiet {
            println!(
                "   {} {}",
                "┌─".dimmed(),
                format!("{} · {}", hook.phase, hook.origin).cyan()
            );
        }

        if hook.live_root_only && !ctx.alt {
            if !quiet {
                println!(
                    "   {} {}",
                    "└─".dimmed(),
                    "skipped (tier install; use --alt to run it on the live root)".yellow()
                );
            }
            continue;
        }

        match run_one(hook, ctx, quiet) {
            Ok(()) => {
                if !quiet {
                    println!("   {} {}", "└─".dimmed(), "ok".green());
                }
            }
            Err(e) => {
                if !quiet {
                    println!("   {} {}", "└─".dimmed(), "failed".red().bold());
                }
                failures.push(format!("{}: {}", hook.origin, e));
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

fn run_one(hook: &Hook, ctx: &HookContext<'_>, quiet: bool) -> Result<(), String> {
    // Build the package-manager compatibility environment first: it rewrites
    // absolute debconf paths and contributes shims for dpkg/alternatives/etc.
    let prepared = crate::compat::prepare(ctx, hook);
    let script = prepared
        .as_ref()
        .map(|p| p.script.as_str())
        .unwrap_or(&hook.script);
    let script_path = write_script(script)?;

    let (program, program_args) = split_program(&hook.program);
    let mut command = Command::new(program);
    command.args(program_args);
    command.arg(&script_path);

    let mut hook_args = hook.args.clone();
    // dpkg calls `preinst upgrade <old>` and `postinst configure <old>`;
    // supply the previous version dynamically for Debian upgrade hooks.
    if hook.origin.starts_with("deb ") && hook.phase.ends_with("upgrade") {
        if let Some(old) = ctx.old_version {
            hook_args.push(old.to_string());
        }
    }

    // XBPS passes six positional arguments to INSTALL/REMOVE:
    // action, pkgname, version, update, conf, arch.
    match hook.origin.as_str() {
        "xbps INSTALL" | "xbps REMOVE" => {
            let action = hook_args
                .first()
                .cloned()
                .unwrap_or_else(|| "post".to_string());
            let update = if hook.origin == "xbps INSTALL" && ctx.old_version.is_some() {
                "yes"
            } else {
                "no"
            };
            hook_args = vec![
                action,
                ctx.name.to_string(),
                ctx.version.to_string(),
                update.to_string(),
                "no".to_string(),
                crate::compat::tools::native_arch().to_string(),
            ];
        }
        // apk scripts receive the new version, plus the old version on
        // upgrades. Trigger scripts are called with their own contract.
        origin if origin.starts_with("apk .") && !origin.contains(".trigger") => {
            let mut args = vec![ctx.version.to_string()];
            if hook.phase.ends_with("upgrade") {
                if let Some(old) = ctx.old_version {
                    args.push(old.to_string());
                }
            }
            hook_args = args;
        }
        _ => {}
    }
    command.args(&hook_args);

    // A stable, documented hook environment. Packages should never need to
    // guess paths: everything is exported explicitly.
    command
        .env("CIT_PKG_NAME", ctx.name)
        .env("CIT_PKG_VERSION", ctx.version)
        .env("CIT_PKG_REPO", ctx.repo)
        .env("CIT_PKG_TIER", ctx.tier.to_string())
        .env("CIT_INSTALL_DIR", ctx.install_dir)
        .env("CIT_ROOT", crate::citadel::root())
        .env("CIT_USER", crate::citadel::user())
        .env("CIT_HOOK_PHASE", &hook.phase);

    if let Some(old) = ctx.old_version {
        command.env("CIT_OLD_VERSION", old);
    }

    // XBPS-style aliases.
    command
        .env("PKGNAME", ctx.name)
        .env("VERSION", ctx.version)
        .env(
            "UPDATE",
            if ctx.old_version.is_some() {
                "yes"
            } else {
                "no"
            },
        );

    if let Some(prepared) = &prepared {
        for (key, value) in &prepared.env {
            command.env(key, value);
        }
    }

    if ctx.install_dir.is_dir() {
        command.current_dir(ctx.install_dir);
    } else if let Some(parent) = ctx.install_dir.parent() {
        if parent.is_dir() {
            command.current_dir(parent);
        }
    }

    let output = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();

    let mut child = match output {
        Ok(child) => child,
        Err(e) => {
            let _ = fs::remove_file(&script_path);
            return Err(format!("failed to execute hook: {}", e));
        }
    };

    // Stream both pipes as the hook runs, so long scriptlets are visible
    // immediately instead of appearing only after the process exits.
    let readers: Vec<std::thread::JoinHandle<()>> = [
        child
            .stdout
            .take()
            .map(|pipe| -> Box<dyn std::io::Read + Send> { Box::new(pipe) }),
        child
            .stderr
            .take()
            .map(|pipe| -> Box<dyn std::io::Read + Send> { Box::new(pipe) }),
    ]
    .into_iter()
    .flatten()
    .map(|pipe| std::thread::spawn(move || print_hook_stream(pipe, quiet)))
    .collect();

    let status = match child.wait() {
        Ok(status) => status,
        Err(e) => {
            let _ = fs::remove_file(&script_path);
            return Err(format!("failed to wait for hook: {}", e));
        }
    };

    for reader in readers {
        let _ = reader.join();
    }
    let _ = fs::remove_file(&script_path);

    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(code) => format!("exit status {}", code),
            None => "terminated by signal".to_string(),
        })
    }
}

fn print_hook_stream<R: std::io::Read>(pipe: R, quiet: bool) {
    use std::io::BufRead;
    for line in std::io::BufReader::new(pipe).lines() {
        match line {
            Ok(line) if !quiet => println!("   {} {}", "│".dimmed(), line),
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

fn split_program(program: &[String]) -> (&str, &[String]) {
    match program.split_first() {
        Some((first, rest)) => (first.as_str(), rest),
        None => (DEFAULT_SHELL, &[]),
    }
}

static HOOK_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn write_script(script: &str) -> Result<PathBuf, String> {
    let n = HOOK_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("hook-{}-{}.sh", std::process::id(), n);

    // Prefer the CIT cache, but fall back to the system temp dir so hooks also
    // work in restricted environments (and while /citadel is being set up).
    let candidates = [
        crate::citadel::cache_dir().join("hooks"),
        std::env::temp_dir().join("cit-hooks"),
    ];

    let mut last_error = String::from("no writable hook directory");
    for dir in candidates {
        if let Err(e) = fs::create_dir_all(&dir) {
            last_error = format!("{}: {}", dir.display(), e);
            continue;
        }
        let path = dir.join(&name);
        let written =
            fs::File::create(&path).and_then(|mut file| file.write_all(script.as_bytes()));
        match written {
            Ok(()) => return Ok(path),
            Err(e) => last_error = format!("{}: {}", path.display(), e),
        }
    }

    Err(format!("hook script: {}", last_error))
}

// ─────────────────────────────────────────────────────────────────────────────
// Persistence (for later remove/upgrade)
// ─────────────────────────────────────────────────────────────────────────────

const STORE_DIR: &str = ".cit";
const STORE_FILE: &str = "hooks.toml";

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct HookFile {
    #[serde(default)]
    hooks: Vec<Hook>,
}

/// Copy discovered hooks into `<install_dir>/.cit/hooks.toml`.
///
/// This runs after extraction, so the hooks survive until the package is
/// removed even though the original archive has been deleted from the cache.
pub fn store(install_dir: &Path, hooks: &[Hook]) -> Result<(), String> {
    if hooks.is_empty() {
        return Ok(());
    }
    let dir = install_dir.join(STORE_DIR);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = HookFile {
        hooks: hooks.to_vec(),
    };
    let content = toml::to_string_pretty(&file).map_err(|e| e.to_string())?;
    fs::write(dir.join(STORE_FILE), content).map_err(|e| e.to_string())
}

/// Load hooks stored by a previous install. Missing metadata is not an error.
pub fn load_stored(install_dir: &Path) -> Vec<Hook> {
    let path = install_dir.join(STORE_DIR).join(STORE_FILE);
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    toml::from_str::<HookFile>(&content)
        .map(|file| file.hooks)
        .unwrap_or_default()
}

// ─────────────────────────────────────────────────────────────────────────────
// Format helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Read a member of a tar archive (any compression GNU tar understands).
pub(crate) fn tar_member(pkg_path: &Path, member: &str) -> Option<String> {
    let candidates = [member.to_string(), format!("./{}", member)];
    for candidate in candidates {
        let output = Command::new("tar")
            .arg("--ignore-zeros")
            .arg("-xOf")
            .arg(pkg_path)
            .arg(&candidate)
            .output()
            .ok()?;
        if output.status.success() && !output.stdout.is_empty() {
            return Some(String::from_utf8_lossy(&output.stdout).to_string());
        }
    }
    None
}

/// Read a member of a `.deb`'s `control.tar.*`.
/// Extract a `.deb`'s `control.tar.*` once and return the directory holding
/// the maintainer scripts. The caller removes it.
fn deb_control_dir(pkg_path: &Path) -> Option<PathBuf> {
    let list = Command::new("ar").arg("t").arg(pkg_path).output().ok()?;
    if !list.status.success() {
        return None;
    }
    let listing = String::from_utf8_lossy(&list.stdout);
    let control = listing
        .lines()
        .find(|line| line.starts_with("control.tar"))?
        .trim()
        .to_string();

    let extracted = Command::new("ar")
        .arg("p")
        .arg(pkg_path)
        .arg(&control)
        .output()
        .ok()?;
    if !extracted.status.success() || extracted.stdout.is_empty() {
        return None;
    }

    let n = HOOK_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tar_path =
        std::env::temp_dir().join(format!("cit-control-{}-{}.tar", std::process::id(), n));
    fs::write(&tar_path, &extracted.stdout).ok()?;

    let dir = std::env::temp_dir().join(format!("cit-control-{}-{}", std::process::id(), n));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).ok()?;

    let status = Command::new("tar")
        .arg("-xf")
        .arg(&tar_path)
        .arg("-C")
        .arg(&dir)
        .status()
        .ok()?;
    let _ = fs::remove_file(&tar_path);

    if status.success() {
        Some(dir)
    } else {
        let _ = fs::remove_dir_all(&dir);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cit-hooks-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tar_file(dir: &Path, member: &str, content: &str) -> PathBuf {
        let src = dir.join(member);
        if let Some(parent) = src.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&src, content).unwrap();
        let pkg = dir.join("pkg.pkg");
        let status = Command::new("tar")
            .arg("-cf")
            .arg(&pkg)
            .arg("-C")
            .arg(dir)
            .arg(member)
            .status()
            .unwrap();
        assert!(status.success());
        pkg
    }

    #[test]
    fn arch_install_generates_only_defined_phases() {
        let dir = temp_dir("arch-functional");
        let pkg = tar_file(
            &dir,
            ".INSTALL",
            "pre_install() { :; }\npost_install() { :; }\npost_upgrade() { :; }\n",
        );
        let hooks = discover_arch(&pkg);
        let phases: Vec<&str> = hooks.iter().map(|h| h.phase.as_str()).collect();
        assert!(phases.contains(&"pre-install"));
        assert!(phases.contains(&"post-install"));
        assert!(phases.contains(&"post-upgrade"));
        assert!(!phases.contains(&"pre-remove"));
        assert!(hooks.iter().any(|h| h.script.contains("post_install")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apk_scripts_map_to_phases() {
        let dir = temp_dir("apk");
        let pkg = tar_file(&dir, ".post-install", "#!/bin/sh\necho apk\n");
        let hooks = discover_apk(&pkg);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].phase, "post-install");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apk_trigger_is_discovered_as_live_root_only() {
        let dir = temp_dir("apk-trigger");
        let pkg = tar_file(
            &dir,
            ".trigger",
            "#!/bin/sh\n/usr/sbin/update-ca-certificates\n",
        );
        let hooks = discover_apk(&pkg);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].phase, "post-install");
        assert!(hooks[0].origin.contains(".trigger"));
        assert!(hooks[0].live_root_only);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apk_multistream_archive_is_read() {
        // Signed APKs are concatenated gzip/tar streams: signature, control,
        // then data. Hooks live in a stream that is not the first one.
        let dir = temp_dir("apk-multi");
        let meta = dir.join("meta");
        fs::create_dir_all(&meta).unwrap();
        fs::write(meta.join(".PKGINFO"), "pkgname = demo\n").unwrap();
        let first = dir.join("first.tgz");
        assert!(Command::new("tar")
            .args([
                "czf",
                first.to_str().unwrap(),
                "-C",
                meta.to_str().unwrap(),
                "."
            ])
            .status()
            .unwrap()
            .success());

        let control = dir.join("control");
        fs::create_dir_all(&control).unwrap();
        fs::write(control.join(".post-install"), "#!/bin/sh\necho hi\n").unwrap();
        let second = dir.join("second.tgz");
        assert!(Command::new("tar")
            .args([
                "czf",
                second.to_str().unwrap(),
                "-C",
                control.to_str().unwrap(),
                "."
            ])
            .status()
            .unwrap()
            .success());

        let pkg = dir.join("signed.apk");
        let mut bytes = fs::read(&first).unwrap();
        bytes.extend(fs::read(&second).unwrap());
        fs::write(&pkg, bytes).unwrap();

        let hooks = discover_apk(&pkg);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].phase, "post-install");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn xbps_install_gets_pre_and_post_actions() {
        let dir = temp_dir("xbps");
        let pkg = tar_file(&dir, "INSTALL", "echo \"$1\"\n");
        let hooks = discover_xbps(&pkg);
        assert!(hooks
            .iter()
            .any(|h| h.phase == "pre-install" && h.args == vec!["pre"]));
        assert!(hooks
            .iter()
            .any(|h| h.phase == "post-install" && h.args == vec!["post"]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deb_maintainer_scripts_are_discovered() {
        let dir = temp_dir("deb");
        let ctl = dir.join("ctl");
        fs::create_dir_all(&ctl).unwrap();
        fs::write(ctl.join("postinst"), "#!/bin/sh\necho deb\n").unwrap();
        fs::write(ctl.join("preinst"), "#!/bin/sh\necho deb-pre\n").unwrap();
        fs::write(ctl.join("prerm"), "#!/bin/sh\necho deb-rm\n").unwrap();
        let status = Command::new("tar")
            .args([
                "cf",
                "control.tar",
                "-C",
                "ctl",
                "postinst",
                "preinst",
                "prerm",
            ])
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(status.success());
        let pkg = dir.join("pkg.deb");
        let status = Command::new("ar")
            .args(["rc", pkg.to_str().unwrap(), "control.tar"])
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(status.success());

        let hooks = discover_deb(&pkg);
        assert!(hooks
            .iter()
            .any(|h| h.phase == "post-install" && h.args == vec!["configure"]));
        assert!(hooks
            .iter()
            .any(|h| h.phase == "pre-upgrade" && h.args == vec!["upgrade"]));
        assert!(hooks
            .iter()
            .any(|h| h.phase == "post-upgrade" && h.args == vec!["configure"]));
        assert!(hooks
            .iter()
            .any(|h| h.phase == "pre-remove" && h.args == vec!["remove"]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn citpkg_hooks_are_discovered() {
        let dir = temp_dir("citpkg");
        let script = dir.join("post-install.sh");
        fs::write(&script, "#!/bin/sh\necho citpkg\n").unwrap();
        let pkg = dir.join("demo.citpkg");
        let file = fs::File::create(&pkg).unwrap();
        let encoder = zstd::Encoder::new(file, 3).unwrap();
        let mut builder = tar::Builder::new(encoder);
        builder
            .append_path_with_name(&script, "hooks/post-install.sh")
            .unwrap();
        builder.finish().unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let hooks = discover_citpkg(&pkg);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].phase, "post-install");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_and_load_roundtrip() {
        let dir = temp_dir("store");
        let hooks = vec![Hook::shell("post-install", "echo hi\n".into(), "test")];
        store(&dir, &hooks).unwrap();
        let loaded = load_stored(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].phase, "post-install");
        assert_eq!(loaded[0].program, vec!["/bin/sh".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shebang_program_is_honoured() {
        let sh = Hook::shell("post-install", "#!/bin/sh\ntrue\n".to_string(), "test");
        assert_eq!(sh.program, vec!["/bin/sh".to_string()]);

        // A missing interpreter must not make the hook unrunnable.
        let missing = Hook::shell(
            "post-install",
            "#!/definitely/not/here\ntrue\n".to_string(),
            "test",
        );
        assert_eq!(missing.program, vec!["/bin/sh".to_string()]);
    }

    #[test]
    fn hooks_receive_context_and_exit_status_matters() {
        let dir = temp_dir("run");
        let ctx = HookContext::new("demo", "1.0-1", "local", 4, &dir);

        let ok = vec![Hook::shell(
            "pre-install",
            "echo \"$CIT_PKG_NAME $CIT_PKG_VERSION $CIT_PKG_REPO t$CIT_PKG_TIER\"\n".into(),
            "test",
        )];
        assert!(run_phase("pre-install", &ok, &ctx).is_ok());

        let bad = vec![Hook::shell("pre-install", "exit 7\n".into(), "test")];
        let err = run_phase("pre-install", &bad, &ctx).unwrap_err();
        assert!(err.contains("exit status 7"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn xbps_and_apk_hooks_get_positional_arguments() {
        let dir = temp_dir("args");
        let log = dir.join("args.txt");

        let write_args = |phase: &str, origin: &str| Hook {
            phase: phase.to_string(),
            program: vec!["/bin/sh".to_string()],
            script: format!("printf '%s\\n' \"$@\" > {}\n", log.display()),
            args: vec!["post".to_string()],
            origin: origin.to_string(),
            templates: None,
            live_root_only: false,
        };

        // XBPS: action, pkgname, version, update, conf, arch.
        let ctx = HookContext::new("demo", "2.0_1", "void", 4, &dir).upgrading("1.0_1");
        let hook = write_args("post-upgrade", "xbps INSTALL");
        assert!(run_phase("post-upgrade", &[hook], &ctx).is_ok());
        let got = fs::read_to_string(&log).unwrap();
        assert_eq!(
            got.lines().collect::<Vec<_>>(),
            vec![
                "post",
                "demo",
                "2.0_1",
                "yes",
                "no",
                crate::compat::tools::native_arch()
            ]
        );

        // APK upgrades receive the new and old versions; installs only the new.
        let hook = write_args("post-upgrade", "apk .post-upgrade");
        assert!(run_phase("post-upgrade", &[hook], &ctx).is_ok());
        assert_eq!(
            fs::read_to_string(&log)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            vec!["2.0_1", "1.0_1"]
        );

        let hook = write_args("post-install", "apk .post-install");
        let install_ctx = HookContext::new("demo", "2.0_1", "alpine", 4, &dir);
        assert!(run_phase("post-install", &[hook], &install_ctx).is_ok());
        assert_eq!(
            fs::read_to_string(&log)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            vec!["2.0_1"]
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
