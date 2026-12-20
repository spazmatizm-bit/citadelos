//! Built-in replacements for the package-manager helper commands that
//! native packages assume are present on the host.
//!
//! CIT installs Arch, Debian, Alpine, Void and RPM packages without using the
//! distro's package manager. Some packages still ship maintainer scripts that
//! call `dpkg`, `dpkg-query`, `update-alternatives`, `debconf` or a handful of
//! service/cache helpers. Those scripts are part of the package, so refusing to
//! run them would silently skip important configuration.
//!
//! For every hook CIT creates a private directory containing small POSIX `sh`
//! shims. The shims call back into the running `cit` binary:
//!
//! ```text
//! hook process
//!   PATH=/tmp/…/bin:/package/usr/bin:…
//!   dpkg -s foo
//!     └─ exec cit __compat dpkg -s foo
//!          └─ answers from the CIT registry (and /var/lib/dpkg/status if any)
//! ```
//!
//! Nothing is installed into `/usr/bin` and the host package manager is never
//! invoked. The generated shims only live for the duration of one hook.

pub mod deb;
pub(crate) mod tools;
mod version;

use crate::citadel;
use crate::hooks::{Hook, HookContext};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static PREPARE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Tools that are always emulated for Debian maintainer scripts.
const DEB_TOOLS: &[&str] = &[
    "dpkg",
    "dpkg-query",
    "dpkg-divert",
    "dpkg-statoverride",
    "dpkg-trigger",
    "dpkg-maintscript-helper",
    "dpkg-reconfigure",
    "update-alternatives",
    "debconf",
    "debconf-communicate",
    "debconf-set-selections",
    "debconf-show",
    "ucf",
    "ucfq",
    "ucfr",
];

/// Helpers commonly called by scriptlets of every format. They are pass-through
/// when a real implementation exists and harmless no-ops otherwise.
const GENERIC_TOOLS: &[&str] = &[
    "systemctl",
    "service",
    "invoke-rc.d",
    "update-rc.d",
    "deb-systemd-helper",
    "deb-systemd-invoke",
    "start-stop-daemon",
    "ldconfig",
    "update-ca-certificates",
    "update-desktop-database",
    "gtk-update-icon-cache",
    "glib-compile-schemas",
    "update-mime-database",
    "fc-cache",
    "mandb",
    "install-info",
    "depmod",
    "update-initramfs",
    "update-grub",
    "mkinitcpio",
    "texhash",
    "systemd-sysusers",
    "systemd-tmpfiles",
    "sysctl",
    "pam-auth-update",
    "restorecon",
    "selinuxenabled",
    "ischroot",
    "useradd",
    "usermod",
    "userdel",
    "groupadd",
    "groupmod",
    "groupdel",
    "adduser",
    "addgroup",
    "deluser",
    "delgroup",
    "getent",
    "perl",
    "pacman",
    "pacman-key",
    "pacman-conf",
    "vercmp",
    "apk",
    "xbps-query",
    "xbps-uhelper",
    "xbps-pkgdb",
    "xbps-reconfigure",
    "xbps-alternatives",
    "xbps-install",
    "xbps-remove",
    "rpm",
    "dnf",
    "yum",
    "zypper",
];

/// Whether a tool name is answered by the compatibility shims. Tier installs
/// may only execute emulated tools (they are no-ops or tree-scoped); anything
/// else would mutate the host.
pub fn emulates_tool(tool: &str) -> bool {
    GENERIC_TOOLS.contains(&tool) || DEB_TOOLS.contains(&tool)
}

/// A prepared hook execution environment. Dropping it removes the shim
/// directory.
pub struct Prepared {
    dir: PathBuf,
    pub script: String,
    pub env: Vec<(String, String)>,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Build the compatibility environment for one hook.
///
/// This is deliberately best-effort: if a temporary directory cannot be
/// created the hook still runs, just without shims.
pub fn prepare(ctx: &HookContext<'_>, hook: &Hook) -> Option<Prepared> {
    let n = PREPARE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let base = citadel::cache_dir().join("compat");
    let dir = base.join(format!("run-{}-{}", std::process::id(), n));
    if fs::create_dir_all(dir.join("bin")).is_err() {
        let fallback =
            std::env::temp_dir().join(format!("cit-compat-{}-{}", std::process::id(), n));
        if fs::create_dir_all(fallback.join("bin")).is_err() {
            return None;
        }
        return prepare_in(ctx, hook, fallback);
    }
    prepare_in(ctx, hook, dir)
}

fn prepare_in(ctx: &HookContext<'_>, hook: &Hook, dir: PathBuf) -> Option<Prepared> {
    let bin = dir.join("bin");
    let deb = hook.origin.starts_with("deb ");
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cit"));

    let mut tools: Vec<&str> = GENERIC_TOOLS.to_vec();
    if deb {
        tools.extend_from_slice(DEB_TOOLS);
    }

    for tool in tools {
        write_shim(&bin, tool, &exe).ok()?;
    }

    // Debconf scripts source an absolute path. Point that path at our stub so
    // the host does not need a real debconf installation.
    let templates = if deb {
        let stub = dir.join("confmodule");
        fs::write(&stub, CONFMODULE).ok()?;
        let templates_path = hook
            .templates
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| {
                let path = dir.join("templates");
                fs::write(&path, text).ok();
                path
            });
        templates_path
    } else {
        None
    };

    let mut script = hook.script.clone();
    if deb {
        let stub = dir.join("confmodule");
        let quoted = shell_quote(&stub.to_string_lossy());
        script = script.replace("/usr/share/debconf/confmodule", &quoted);
        script = script.replace("/usr/share/debconf/confmodule.sh", &quoted);
    }

    // Hooks often hard-code the package-manager binary they know
    // (`/usr/bin/pacman`, `usr/bin/pacman-key`, `vercmp`, …). On a system
    // without those programs that either fails or executes a copy unpacked
    // from the package itself. Route them through the CIT shims instead.
    script = neutralize_managed_tools(&script);

    // Tier installs are scoped to a private tree. Debian maintainer scripts
    // are not consistently DPKG_ROOT-aware, so rewrite absolute filesystem
    // references to live below DPKG_ROOT. `--alt` installs act on the live
    // root and must not be rewritten.
    if !ctx.alt {
        if hook.phase == "post-install" || hook.phase == "post-upgrade" {
            ensure_root_skeleton(ctx.install_dir);
        }
        script = rewrite_for_root(&script, ctx.install_dir);
    }

    let state = state_dir_for(ctx);
    let root = ctx.install_dir.to_string_lossy().to_string();

    let mut env: Vec<(String, String)> = Vec::new();
    env.push(("CIT_COMPAT_BIN".into(), exe.to_string_lossy().to_string()));
    env.push(("CIT_COMPAT_PKG_NAME".into(), ctx.name.to_string()));
    env.push(("CIT_COMPAT_PKG_VERSION".into(), ctx.version.to_string()));
    env.push(("CIT_COMPAT_PKG_REPO".into(), ctx.repo.to_string()));
    env.push(("CIT_COMPAT_TIER".into(), ctx.tier.to_string()));
    env.push((
        "CIT_COMPAT_ALT".into(),
        if ctx.alt { "1" } else { "0" }.into(),
    ));
    env.push(("CIT_COMPAT_ROOT".into(), root.clone()));
    env.push(("CIT_COMPAT_INSTALL_DIR".into(), root.clone()));
    env.push((
        "CIT_COMPAT_STATE".into(),
        state.to_string_lossy().to_string(),
    ));
    env.push((
        "CIT_COMPAT_SHIM_DIR".into(),
        bin.to_string_lossy().to_string(),
    ));
    env.push((
        "CIT_COMPAT_MAINTSCRIPT".into(),
        hook.origin.trim_start_matches("deb ").to_string(),
    ));

    if let Some(templates) = &templates {
        env.push((
            "CIT_COMPAT_DEBCONF_TEMPLATES".into(),
            templates.to_string_lossy().to_string(),
        ));
    } else {
        env.push(("CIT_COMPAT_DEBCONF_TEMPLATES".into(), String::new()));
    }

    // dpkg's documented maintainer-script environment. `DPKG_ROOT` scopes
    // normal (tier) installs to the package tree; --alt installs act on the
    // live filesystem and therefore leave it unset, exactly like dpkg --root=/.
    if !ctx.alt {
        env.push(("DPKG_ROOT".into(), root.clone()));
        env.push((
            "DPKG_ADMINDIR".into(),
            ctx.install_dir
                .join("var/lib/dpkg")
                .to_string_lossy()
                .to_string(),
        ));
    }
    if deb {
        env.push(("DEBIAN_FRONTEND".into(), "noninteractive".into()));
        env.push(("DEBCONF_NONINTERACTIVE_SEEN".into(), "true".into()));
        env.push(("DPKG_MAINTSCRIPT_PACKAGE".into(), ctx.name.to_string()));
        env.push((
            "DPKG_MAINTSCRIPT_NAME".into(),
            hook.origin.trim_start_matches("deb ").to_string(),
        ));
        env.push(("DPKG_MAINTSCRIPT_ARCH".into(), host_arch().to_string()));
        env.push(("DPKG_MAINTSCRIPT_PACKAGE_REFCOUNT".into(), "1".into()));
        env.push(("DPKG_RUNNING_VERSION".into(), "1.22.0".into()));
    }

    let mut path_parts: Vec<String> = vec![bin.to_string_lossy().to_string()];
    for sub in [
        "usr/local/sbin",
        "usr/sbin",
        "sbin",
        "usr/local/bin",
        "usr/bin",
        "bin",
    ] {
        let candidate = ctx.install_dir.join(sub);
        if candidate.is_dir() {
            path_parts.push(candidate.to_string_lossy().to_string());
        }
    }
    if let Some(existing) = std::env::var_os("PATH") {
        for part in std::env::split_paths(&existing) {
            let value = part.to_string_lossy().to_string();
            if !path_parts.contains(&value) {
                path_parts.push(value);
            }
        }
    }
    env.push(("PATH".into(), path_parts.join(":")));

    Some(Prepared { dir, script, env })
}

fn write_shim(bin: &Path, tool: &str, exe: &Path) -> Result<(), String> {
    let script = format!(
        "#!/bin/sh\nexec {} __compat {} \"$@\"\n",
        shell_quote(&exe.to_string_lossy()),
        tool
    );
    let path = bin.join(tool);
    fs::write(&path, script).map_err(|e| e.to_string())?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-:+".contains(&b))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// Create the minimal directory skeleton expected by maintainer scripts.
///
/// This runs *after* a package tree is in place, so it can never interfere with
/// the staging/rename step used by the installer.
fn ensure_root_skeleton(root: &Path) {
    for dir in [
        "etc",
        "var",
        "var/lib",
        "var/cache",
        "var/log",
        "usr",
        "usr/bin",
        "usr/sbin",
        "usr/lib",
        "usr/share",
        "usr/local",
        "usr/local/bin",
        "usr/local/sbin",
        "usr/local/share",
        "usr/local/lib",
        "lib",
        "lib64",
        "bin",
        "sbin",
        "opt",
        "home",
        "root",
        "tmp",
        "boot",
    ] {
        let _ = fs::create_dir_all(root.join(dir));
    }
}

/// Top-level directories that belong to the package tree in a tier install.
const ROOT_PREFIXES: &[&str] = &[
    "/usr/local",
    "/usr",
    "/etc",
    "/var",
    "/lib64",
    "/lib",
    "/bin",
    "/sbin",
    "/opt",
    "/home",
    "/root",
    "/boot",
];

/// Directories that must keep referring to the live system.
const LIVE_PREFIXES: &[&str] = &[
    "/proc", "/sys", "/dev", "/tmp", "/run", "/nix", "/snap", "/citadel",
];

fn is_boundary(byte: u8) -> bool {
    matches!(
        byte,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | b';'
            | b'|'
            | b'&'
            | b'<'
            | b'>'
            | b'('
            | b')'
            | b'"'
            | b'\''
            | b'`'
            | b'='
            | b':'
            | b','
    )
}

fn starts_component(line: &str, at: usize, prefix: &str) -> bool {
    let rest = &line[at..];
    if !rest.starts_with(prefix) {
        return false;
    }
    let next = rest.as_bytes().get(prefix.len()).copied();
    match next {
        None => true,
        Some(byte) => byte == b'/' || is_boundary(byte) || byte == b'*' || byte == b'?',
    }
}

fn already_rooted(before: &str) -> bool {
    let trimmed = before.trim_end();
    let trimmed = trimmed.trim_end_matches(['"', '\'']);
    trimmed.ends_with("$DPKG_ROOT") || trimmed.ends_with("${DPKG_ROOT}")
}

/// True when the `/` at `at` begins a scoped absolute path: it starts a word,
/// is not already prefixed with `$DPKG_ROOT`, and names one of the package
/// tree's top-level directories.
fn starts_path_at(line: &str, at: usize) -> bool {
    let bytes = line.as_bytes();
    let boundary = at == 0 || is_boundary(bytes[at - 1]);
    boundary
        && !already_rooted(&line[..at])
        && ROOT_PREFIXES
            .iter()
            .any(|prefix| starts_component(line, at, prefix))
}

fn token_end(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() || is_boundary(byte) {
            break;
        }
        i += 1;
    }
    i
}

/// Rewrite absolute paths in a maintainer script so they resolve below `root`.
///
/// The scanner deliberately ignores single-quoted strings and `$DPKG_ROOT`
/// prefixed paths. Commands under `bin`/`sbin` are only redirected when the
/// package actually provides that file; otherwise the host tool remains
/// reachable (this is what makes `perl`, `/bin/sh`, etc. keep working).
/// Package-manager commands that must always be answered by CIT, even when a
/// hook names an absolute path or a path relative to the package root.
const MANAGED_TOOLS: &[&str] = &[
    "pacman",
    "pacman-key",
    "pacman-conf",
    "vercmp",
    "apk",
    "xbps-query",
    "xbps-uhelper",
    "xbps-pkgdb",
    "xbps-reconfigure",
    "xbps-alternatives",
    "xbps-install",
    "xbps-remove",
    "rpm",
    "dnf",
    "yum",
    "zypper",
    "dpkg",
    "dpkg-query",
    "dpkg-divert",
    "dpkg-statoverride",
    "dpkg-trigger",
    "dpkg-maintscript-helper",
    "dpkg-reconfigure",
    "update-alternatives",
    "debconf",
    "debconf-communicate",
    "debconf-set-selections",
    "debconf-show",
    "ucf",
    "ucfq",
    "ucfr",
];

const TOOL_PREFIXES: &[&str] = &[
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
    "usr/local/sbin",
    "usr/local/bin",
    "usr/sbin",
    "usr/bin",
    "sbin",
    "bin",
];

/// Replace command-position references to package-manager binaries with their
/// bare names, so the compatibility shims on `PATH` handle them. Comments and
/// shebangs are left alone; a match must be a complete path token, so
/// `pacman-key` is never mistaken for `pacman`.
fn neutralize_managed_tools(script: &str) -> String {
    let mut out = String::with_capacity(script.len());
    for (index, line) in script.split_inclusive('\n').enumerate() {
        if (index == 0 && line.starts_with("#!")) || line.trim_start().starts_with('#') {
            out.push_str(line);
            continue;
        }
        let mut rewritten = line.to_string();
        for tool in MANAGED_TOOLS {
            for prefix in TOOL_PREFIXES {
                let needle = format!("{}/{}", prefix, tool);
                rewritten = replace_command_token(&rewritten, &needle, tool);
            }
        }
        out.push_str(&rewritten);
    }
    out
}

fn replace_command_token(text: &str, needle: &str, replacement: &str) -> String {
    if !text.contains(needle) {
        return text.to_string();
    }

    let bytes = text.as_bytes();
    let needle = needle.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;

    while index < bytes.len() {
        if bytes[index..].starts_with(needle) {
            let before_ok = index == 0 || command_boundary(bytes[index - 1]);
            let after = index + needle.len();
            let after_ok = after == bytes.len() || command_boundary(bytes[after]);
            if before_ok && after_ok {
                out.push_str(replacement);
                index = after;
                continue;
            }
        }
        let ch = text[index..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        index += ch.len_utf8();
    }

    out
}

fn command_boundary(byte: u8) -> bool {
    // Continue matching path and command-name characters so that
    // `pacman-key` and `/opt/usr/bin/pacman` are not touched when looking for
    // `.../pacman`.
    !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
}

fn rewrite_for_root(script: &str, root: &Path) -> String {
    let mut out = String::with_capacity(script.len());
    for (index, line) in script.split_inclusive('\n').enumerate() {
        if index == 0 && line.starts_with("#!") {
            out.push_str(line);
            continue;
        }
        if line.trim_start().starts_with('#') {
            out.push_str(line);
            continue;
        }
        out.push_str(&rewrite_line(line, root));
    }
    out
}

fn rewrite_line(line: &str, root: &Path) -> String {
    let bytes = line.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut single = false;
    let mut double = false;

    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\'' && !double {
            single = !single;
            out.push(byte);
            i += 1;
            continue;
        }
        if byte == b'"' && !single {
            double = !double;
            out.push(byte);
            i += 1;
            continue;
        }

        if byte == b'/' && !single && starts_path_at(line, i) {
            let end = token_end(line, i);
            let token = &line[i..end];
            let live = LIVE_PREFIXES
                .iter()
                .any(|live| token == *live || token.starts_with(&format!("{}/", live)));
            let bin_tool = is_bin_path(token)
                && !root
                    .join(token.trim_start_matches('/'))
                    .symlink_metadata()
                    .is_ok();
            if !live && !bin_tool {
                out.extend_from_slice(b"${DPKG_ROOT}");
                out.extend_from_slice(token.as_bytes());
                i = end;
                continue;
            }
        }

        out.push(byte);
        i += 1;
    }
    // The scanner only ever inspects ASCII delimiters, so a valid UTF-8 input
    // stays valid; lossy conversion is only a safety net.
    String::from_utf8_lossy(&out).into_owned()
}

fn is_bin_path(path: &str) -> bool {
    [
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
    ]
    .iter()
    .any(|prefix| path == *prefix || path.starts_with(&format!("{}/", prefix)))
}

fn compat_state_dir() -> PathBuf {
    let preferred = citadel::root().join("registry/compat");
    if fs::create_dir_all(&preferred).is_ok() {
        return preferred;
    }
    let fallback = std::env::temp_dir().join("cit-compat-state");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

/// Where a hook's package-manager state lives.
///
/// A tier install must not share alternatives/diversions/debconf with another
/// install root: two packages can legitimately register the same alternative
/// path in different trees. State therefore lives next to the package tree
/// (`.cit-compat/<pkg>`), never inside it — the installer renames the staging
/// directory into place and an early `install_dir` would look like a
/// concurrent install. `--alt` packages act on the live host and use the
/// system-wide state directory.
pub fn state_dir_for(ctx: &HookContext<'_>) -> PathBuf {
    if ctx.alt {
        return compat_state_dir();
    }
    let base = ctx
        .install_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/citadel"));
    let dir = base.join(".cit-compat").join(ctx.name);
    if fs::create_dir_all(&dir).is_ok() {
        dir
    } else {
        compat_state_dir()
    }
}

pub fn host_arch() -> &'static str {
    crate::arch::debian()
}

const CONFMODULE: &str = r#"# CIT debconf compatibility module.
# This is sourced by Debian maintainer scripts in place of the real
# /usr/share/debconf/confmodule. Values and defaults are stored by CIT.
_db() { "$CIT_COMPAT_BIN" __compat debconf "$@"; }
db_version() { return 0; }
db_capb() { return 0; }
db_stop() { return 0; }
db_go() { return 0; }
db_input() { return 0; }
db_beginblock() { return 0; }
db_endblock() { return 0; }
db_title() { return 0; }
db_settitle() { return 0; }
db_progress() { return 0; }
db_data() { return 0; }
db_register() { return 0; }
db_unregister() { return 0; }
db_clear() { return 0; }
db_get() { RET=$(_db get "$1"); _cit_rc=$?; export RET; return $_cit_rc; }
db_metaget() { RET=$(_db metaget "$1" "$2"); _cit_rc=$?; export RET; return $_cit_rc; }
db_fget() { RET=$(_db fget "$1" "$2"); _cit_rc=$?; export RET; return $_cit_rc; }
db_fset() { _db fset "$1" "$2" "$3"; }
db_set() { _db set "$1" "$2"; }
db_subst() { _db subst "$1" "$2" "$3"; }
db_purge() { _db purge "$@"; }
db_reset() { _db reset "$@"; }
db_previous() { return 1; }
db_isdefault() { return 0; }
db_getlang() { echo C; return 0; }
db_x_loadtemplatefile() { return 0; }
"#;

// ─────────────────────────────────────────────────────────────────────────────
// Dispatcher
// ─────────────────────────────────────────────────────────────────────────────

/// Runtime context handed to compatibility commands through the environment.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Ctx {
    pub pkg: String,
    pub version: String,
    pub repo: String,
    pub tier: u8,
    pub alt: bool,
    pub install_dir: PathBuf,
    pub state: PathBuf,
    pub shim_dir: PathBuf,
    pub maint_script: String,
    pub templates: Option<PathBuf>,
}

impl Ctx {
    pub fn from_env() -> Self {
        let env = |key: &str| std::env::var(key).unwrap_or_default();
        let state = std::env::var_os("CIT_COMPAT_STATE")
            .map(PathBuf::from)
            .unwrap_or_else(compat_state_dir);
        let _ = fs::create_dir_all(&state);
        Self {
            pkg: env("CIT_COMPAT_PKG_NAME"),
            version: env("CIT_COMPAT_PKG_VERSION"),
            repo: env("CIT_COMPAT_PKG_REPO"),
            tier: env("CIT_COMPAT_TIER").parse().unwrap_or(0),
            alt: env("CIT_COMPAT_ALT") == "1",
            install_dir: std::env::var_os("CIT_COMPAT_INSTALL_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/")),
            state,
            shim_dir: std::env::var_os("CIT_COMPAT_SHIM_DIR")
                .map(PathBuf::from)
                .unwrap_or_default(),
            maint_script: env("CIT_COMPAT_MAINTSCRIPT"),
            templates: std::env::var_os("CIT_COMPAT_DEBCONF_TEMPLATES")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        }
    }

    /// Root used for filesystem operations performed by compatibility tools.
    ///
    /// Normal tier installs are scoped to the package tree; `--alt` installs
    /// act on the live root.
    pub fn fs_root(&self) -> PathBuf {
        if self.alt {
            PathBuf::from("/")
        } else {
            self.install_dir.clone()
        }
    }

    pub fn root_env(&self) -> Option<String> {
        if self.alt {
            None
        } else {
            Some(self.install_dir.to_string_lossy().to_string())
        }
    }

    /// Map a package-internal logical path (`/usr/bin/foo`) into the scoped
    /// filesystem root.
    ///
    /// Already-scoped paths are returned unchanged: maintainer scripts run
    /// through [`rewrite_for_root`], so a single command may receive both
    /// rewritten and logical arguments depending on how the script quotes it.
    pub fn rooted(&self, path: &str) -> PathBuf {
        let root = self.fs_root();
        if root == Path::new("/") {
            return PathBuf::from(path);
        }
        let candidate = Path::new(path);
        if candidate.starts_with(&root) {
            return candidate.to_path_buf();
        }
        root.join(path.trim_start_matches('/'))
    }

    /// Reverse of [`Self::rooted`] for dpkg query output.
    pub fn logical_path(&self, registered: &str) -> String {
        let path = Path::new(registered);
        if let Some(root) = self.root_env() {
            if let Ok(rel) = path.strip_prefix(&root) {
                return format!("/{}", rel.display());
            }
        }
        registered.to_string()
    }
}

/// An installed package as seen by the compatibility commands.
#[derive(Debug, Clone, Default)]
pub struct PkgInfo {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub status: String,
    pub description: String,
    pub files: Vec<String>,
    /// `explicit` for user-requested packages, `auto` for dependencies.
    pub reason: String,
    /// Repository the package came from, or `host` for host metadata.
    pub origin: String,
    /// Dependency names, used by `pacman -Qd`/`-Qt`/`-T`.
    pub depends: Vec<String>,
}

impl PkgInfo {
    pub fn installed(&self) -> bool {
        self.status.ends_with("installed")
    }

    pub fn explicit(&self) -> bool {
        self.reason != "auto" && self.reason != "dep"
    }

    /// Whether pacman would consider the package part of its native repos.
    /// CIT uses the Arch repositories as the native set; packages from other
    /// formats are foreign, which is what `pacman -Qm` should report.
    pub fn native(&self) -> bool {
        self.origin == "host" || self.origin.starts_with("arch/")
    }

    pub fn status_abbrev(&self) -> &'static str {
        if self.status.ends_with("installed") {
            "ii "
        } else if self.status.ends_with("config-files") {
            "rc "
        } else {
            "un "
        }
    }

    pub fn status_status(&self) -> &str {
        self.status.rsplit(' ').next().unwrap_or("not-installed")
    }
}

/// Read a package's status from the CIT registry, falling back to the host's
/// `dpkg` and `pacman` databases when they exist. CIT records always win.
pub fn package_db(ctx: &Ctx) -> BTreeMap<String, PkgInfo> {
    let mut packages = host_pacman_db();
    packages.extend(host_status_db());

    let reg = crate::registry::Registry::open();
    for entry in reg.installed_packages() {
        let files = reg
            .files_of(&entry.name)
            .into_iter()
            .map(|file| ctx.logical_path(&file.path))
            .collect();
        let depends = if entry.alt {
            crate::pkgmeta::read_dependencies(&crate::install::alt::meta_dir_for(
                &entry.name,
                &entry.path,
            ))
        } else {
            crate::pkgmeta::read_dependencies(Path::new(&entry.path))
        };
        let info = PkgInfo {
            name: entry.name.clone(),
            version: entry.version.clone(),
            arch: host_arch().to_string(),
            status: "install ok installed".to_string(),
            description: format!("Installed by CIT from {}", entry.repo),
            files,
            reason: entry.reason.clone(),
            origin: entry.repo.clone(),
            depends,
        };
        packages.insert(entry.name, info);
    }

    // The package whose hook is running must be visible even during preinst,
    // before the registry entry is written.
    if !ctx.pkg.is_empty() {
        if let Some(package) = packages.get_mut(&ctx.pkg) {
            // Prefer the version and origin from the transaction.
            if !ctx.version.is_empty() {
                package.version = ctx.version.clone();
            }
            if !ctx.repo.is_empty() {
                package.origin = ctx.repo.clone();
            }
        } else {
            packages.insert(
                ctx.pkg.clone(),
                PkgInfo {
                    name: ctx.pkg.clone(),
                    version: ctx.version.clone(),
                    arch: host_arch().to_string(),
                    status: "install ok installed".to_string(),
                    description: format!("Installed by CIT from {}", ctx.repo),
                    files: Vec::new(),
                    reason: "explicit".to_string(),
                    origin: ctx.repo.clone(),
                    depends: Vec::new(),
                },
            );
        }
    }

    packages
}

/// Read the host's pacman local database (`/var/lib/pacman/local`), when one
/// exists. This lets `--alt` hooks and scripts query host packages on an Arch
/// system without requiring the real pacman binary.
fn host_pacman_db() -> BTreeMap<String, PkgInfo> {
    let mut out = BTreeMap::new();
    let Ok(entries) = fs::read_dir("/var/lib/pacman/local") else {
        return out;
    };

    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(content) = fs::read_to_string(dir.join("desc")) else {
            continue;
        };

        let mut name = String::new();
        let mut version = String::new();
        let mut arch = String::new();
        let mut description = String::new();
        let mut reason = "explicit".to_string();
        let mut depends = Vec::new();
        let mut section = "";

        for line in content.lines() {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() {
                // Blank lines separate fields; they are not values.
                continue;
            }
            if let Some(field) = line.strip_prefix('%').and_then(|l| l.strip_suffix('%')) {
                section = field;
                continue;
            }
            match section {
                "NAME" => name = line.trim().to_string(),
                "VERSION" => version = line.trim().to_string(),
                "ARCH" => arch = line.trim().to_string(),
                "DESC" => description = line.trim().to_string(),
                "REASON" => {
                    reason = if line.trim() == "1" {
                        "explicit"
                    } else {
                        "auto"
                    }
                    .to_string()
                }
                "DEPENDS" => {
                    let dep = line.split_whitespace().next().unwrap_or("");
                    if !dep.is_empty() {
                        depends.push(dep.to_string());
                    }
                }
                _ => {}
            }
        }

        if name.is_empty() {
            continue;
        }

        // Local `files` entries are relative to the root, one per line.
        let files = fs::read_to_string(dir.join("files"))
            .map(|text| {
                text.lines()
                    .filter(|line| {
                        let line = line.trim();
                        !line.is_empty() && !line.starts_with('%')
                    })
                    .map(|line| format!("/{}", line.trim_start_matches('/')))
                    .collect()
            })
            .unwrap_or_default();

        out.insert(
            name.clone(),
            PkgInfo {
                name,
                version,
                arch,
                status: "install ok installed".to_string(),
                description,
                files,
                reason,
                origin: "arch".to_string(),
                depends,
            },
        );
    }

    out
}

fn host_status_db() -> BTreeMap<String, PkgInfo> {
    let mut out = BTreeMap::new();
    let Ok(content) = fs::read_to_string("/var/lib/dpkg/status") else {
        return out;
    };
    for para in content.split("\n\n") {
        let mut name = String::new();
        let mut version = String::new();
        let mut arch = String::new();
        let mut status = String::new();
        let mut description = String::new();
        let mut depends = Vec::new();
        let mut in_description = false;
        for line in para.lines() {
            if in_description && line.starts_with(' ') {
                if !description.is_empty() {
                    description.push('\n');
                }
                description.push_str(line);
                continue;
            }
            in_description = false;
            if let Some(value) = line.strip_prefix("Package: ") {
                name = value.trim().to_string();
            } else if let Some(value) = line.strip_prefix("Version: ") {
                version = value.trim().to_string();
            } else if let Some(value) = line.strip_prefix("Architecture: ") {
                arch = value.trim().to_string();
            } else if let Some(value) = line.strip_prefix("Status: ") {
                status = value.trim().to_string();
            } else if let Some(value) = line.strip_prefix("Depends: ") {
                for dep in value.split(',') {
                    let base = dep
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .split(['(', '|'])
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !base.is_empty() && !depends.iter().any(|existing| existing == base) {
                        depends.push(base.to_string());
                    }
                }
            } else if let Some(value) = line.strip_prefix("Description: ") {
                description = value.trim().to_string();
                in_description = true;
            }
        }
        if name.is_empty() {
            continue;
        }
        let files = fs::read_to_string(format!("/var/lib/dpkg/info/{}.list", name))
            .map(|text| text.lines().map(|l| l.to_string()).collect())
            .unwrap_or_default();
        out.insert(
            name.clone(),
            PkgInfo {
                name,
                version,
                arch,
                status,
                description,
                files,
                reason: "explicit".to_string(),
                origin: "host".to_string(),
                depends,
            },
        );
    }
    out
}

pub fn dispatch(args: &[String]) -> i32 {
    let Some(tool) = args.first() else {
        eprintln!("cit compat: missing tool name");
        return 2;
    };
    let rest = &args[1..];
    let ctx = Ctx::from_env();

    match tool.as_str() {
        "dpkg" => deb::dpkg(&ctx, rest),
        "dpkg-query" => deb::dpkg_query(&ctx, rest),
        "dpkg-divert" => deb::dpkg_divert(&ctx, rest),
        "dpkg-statoverride" => deb::dpkg_statoverride(&ctx, rest),
        "dpkg-trigger" => deb::dpkg_trigger(&ctx, rest),
        "dpkg-maintscript-helper" => deb::maintscript_helper(&ctx, rest),
        "dpkg-reconfigure" => 0,
        "update-alternatives" => deb::update_alternatives(&ctx, rest),
        "debconf" => deb::debconf(&ctx, rest),
        "debconf-communicate" | "debconf-set-selections" | "debconf-show" => 0,
        "ucf" => deb::ucf(&ctx, rest),
        "ucfq" => deb::ucfq(&ctx, rest),
        "ucfr" => deb::ucfr(&ctx, rest),
        _ => tools::dispatch(&ctx, tool, rest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_quoting_is_safe() {
        assert_eq!(shell_quote("/usr/bin/cit"), "/usr/bin/cit");
        assert_eq!(shell_quote("/tmp/a b/cit"), "'/tmp/a b/cit'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn arch_names_match_dpkg() {
        assert!(!host_arch().is_empty());
    }

    fn rewrite_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "cit-rewrite-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn absolute_paths_are_scoped_to_the_package_tree() {
        let root = rewrite_root("scope");
        let script = "#!/bin/sh\n# /etc/comment stays\nCERTS=/etc/ca-certificates.conf\n\
                      cp /usr/share/foo /etc/foo\ncat /proc/cpuinfo /dev/null /tmp/x\n";
        let rewritten = rewrite_for_root(script, &root);
        assert!(rewritten.starts_with("#!/bin/sh"));
        assert!(rewritten.contains("# /etc/comment stays"));
        assert!(rewritten.contains("CERTS=${DPKG_ROOT}/etc/ca-certificates.conf"));
        assert!(rewritten.contains("cp ${DPKG_ROOT}/usr/share/foo ${DPKG_ROOT}/etc/foo"));
        assert!(rewritten.contains("cat /proc/cpuinfo /dev/null /tmp/x"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rewrite_respects_quotes_variables_and_existing_rooting() {
        let root = rewrite_root("quotes");
        let script = "echo '/etc/single';\necho \"/etc/double\"\necho \"$DPKG_ROOT/etc/x\"\n\
                      echo ${DPKG_ROOT}/etc/y\n";
        let rewritten = rewrite_for_root(script, &root);
        assert!(rewritten.contains("echo '/etc/single';"));
        assert!(rewritten.contains("echo \"${DPKG_ROOT}/etc/double\""));
        assert!(rewritten.contains("\"$DPKG_ROOT/etc/x\""));
        assert!(rewritten.contains("${DPKG_ROOT}/etc/y"));
        // No accidental double-rooting.
        assert!(!rewritten.contains("$DPKG_ROOT${DPKG_ROOT}"));
        assert!(!rewritten.contains("${DPKG_ROOT}$DPKG_ROOT"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn host_tools_stay_on_the_host_but_packaged_tools_are_scoped() {
        let root = rewrite_root("bins");
        // The package provides its own /usr/bin/demo, so its absolute path is
        // rewritten; /bin/sh belongs to the host and must keep working.
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        std::fs::write(root.join("usr/bin/demo"), "#!/bin/sh\n").unwrap();
        let script = "#!/bin/sh\n/usr/bin/demo --help\n/bin/sh -c true\n";
        let rewritten = rewrite_for_root(script, &root);
        assert!(rewritten.contains("${DPKG_ROOT}/usr/bin/demo --help"));
        assert!(rewritten.contains("/bin/sh -c true"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rewrite_preserves_non_ascii_text() {
        let root = rewrite_root("utf8");
        let script = "echo 'NetLock_Arany_=Class_Gold=_Főtanúsítvány.crt' /etc/ünïcode\n";
        let rewritten = rewrite_for_root(script, &root);
        assert!(rewritten.contains("Főtanúsítvány.crt"));
        assert!(rewritten.contains("${DPKG_ROOT}/etc/ünïcode"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn package_manager_paths_are_neutralized() {
        let script = "#!/bin/sh\n\
                      usr/bin/pacman-key --populate archlinux\n\
                      /usr/bin/vercmp 1.0 2.0\n\
                      if /usr/bin/pacman -Qq glibc; then :; fi\n\
                      echo '/opt/usr/bin/pacman stays'\n\
                      # /usr/bin/pacman in a comment stays\n";
        let rewritten = neutralize_managed_tools(script);
        assert!(rewritten.starts_with("#!/bin/sh\n"));
        assert!(rewritten.contains("\npacman-key --populate archlinux"));
        assert!(rewritten.contains("\nvercmp 1.0 2.0"));
        assert!(rewritten.contains("if pacman -Qq glibc; then"));
        assert!(rewritten.contains("/opt/usr/bin/pacman stays"));
        assert!(rewritten.contains("# /usr/bin/pacman in a comment stays"));
        assert!(!rewritten.contains("usr/bin/pacman-key --populate"));
    }

    #[test]
    fn neutralizer_does_not_split_longer_tool_names() {
        let rewritten =
            neutralize_managed_tools("/usr/bin/pacman-key -l\n/usr/bin/pacman-conf RootDir\n");
        assert!(rewritten.contains("pacman-key -l"));
        assert!(rewritten.contains("pacman-conf RootDir"));
        assert!(!rewritten.contains("pacman -key"));
        assert!(!rewritten.contains("pacman -conf"));
    }
}
