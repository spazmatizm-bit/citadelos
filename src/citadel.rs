use colored::Colorize;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub const CITADEL_ROOT: &str = "/citadel";

const SUDO_REEXEC_ENV: &str = "CIT_SUDO_REEXEC";

pub fn root() -> PathBuf {
    PathBuf::from(CITADEL_ROOT)
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
}

pub fn user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".to_string())
}

pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// True when this process was started by our own `sudo` escalation.
pub fn was_escalated() -> bool {
    std::env::var_os(SUDO_REEXEC_ENV).is_some()
}

/// Re-run the current `cit` command through `sudo`.
///
/// The invoking user's `HOME` and `USER` are forwarded so commands that inspect
/// legacy user-scoped trees keep referring to that user.
pub fn reexec_with_sudo(extra_env: &[(&str, String)]) -> Result<(), String> {
    if is_root() {
        return Ok(());
    }
    if was_escalated() {
        return Err("root privileges are required, but sudo did not grant them".to_string());
    }

    let exe =
        std::env::current_exe().map_err(|e| format!("cannot locate the cit executable: {}", e))?;
    let user = user();
    let home = home();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();

    println!(
        "{} root privileges are required; requesting sudo...",
        "::".blue().bold()
    );

    let mut cmd = Command::new("sudo");
    cmd.arg("env")
        .arg(format!("{}=1", SUDO_REEXEC_ENV))
        .arg(format!("USER={}", user))
        .arg(format!("LOGNAME={}", user))
        .arg(format!("HOME={}", home.display()));
    if let Ok(core_repo) = std::env::var("CIT_CORE_REPO") {
        cmd.arg(format!("CIT_CORE_REPO={}", core_repo));
    }
    for (key, value) in extra_env {
        cmd.arg(format!("{}={}", key, value));
    }
    cmd.arg(&exe).args(&args);

    // `exec` only returns on failure; on success sudo replaces this process
    // and its exit status is the command's exit status.
    let err = cmd.exec();
    Err(format!("failed to run sudo: {}", err))
}

/// Re-run the current command with sudo, forwarding extra environment values.
pub fn escalate(extra_env: &[(&str, String)]) -> Result<(), String> {
    if !is_root() {
        reexec_with_sudo(extra_env)
    } else {
        Ok(())
    }
}

/// Directory that holds the `citadel/core` repository (index.toml + .citpkg files).
///
/// Resolution order:
///   1. `CIT_CORE_REPO` environment variable
///   2. `/citadel/core`
///   3. `~/Documents/CitadelOS/citadelrepo/core`
///   4. `~/CitadelOS/citadelrepo/core`
///   5. `<cwd>/CitadelOS/citadelrepo/core`
pub fn core_repo_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(value) = std::env::var("CIT_CORE_REPO") {
        if !value.trim().is_empty() {
            candidates.push(PathBuf::from(value));
        }
    }

    candidates.push(PathBuf::from("/citadel/core"));

    let home = home();
    candidates.push(home.join("Documents/CitadelOS/citadelrepo/core"));
    candidates.push(home.join("CitadelOS/citadelrepo/core"));

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("CitadelOS/citadelrepo/core"));
    }

    candidates.into_iter().find(|p| p.is_dir())
}

/// Join a single, untrusted path component to `base`.
///
/// Rejects anything that could escape `base` (absolute paths, `..`, separators).
pub fn safe_component(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(format!("invalid path component: '{}'", name));
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(format!("invalid path component: '{}'", name));
    }
    Ok(PathBuf::from(name))
}

/// Join an untrusted relative path to `base`, refusing traversal outside of it.
pub fn safe_join(base: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut out = base.to_path_buf();
    for component in rel.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unsafe archive path: {}", rel.display()));
            }
        }
    }
    if !out.starts_with(base) {
        return Err(format!("unsafe archive path: {}", rel.display()));
    }
    Ok(out)
}

/// Resolve `.`/`..` without touching the filesystem.
pub fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => out.push("/"),
            Component::Prefix(_) => return None,
            Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
        }
    }
    Some(out)
}

/// True when `candidate` (after lexical normalization) stays inside `base`.
pub fn path_within(base: &Path, candidate: &Path) -> bool {
    match (normalize_lexical(base), normalize_lexical(candidate)) {
        (Some(base), Some(candidate)) => candidate.starts_with(base),
        _ => false,
    }
}

pub fn cache_dir() -> PathBuf {
    root().join("cache")
}

pub fn is_initialized() -> bool {
    let root = Path::new(CITADEL_ROOT);
    root.exists()
        && root.join("registry").exists()
        && root.join("cache").exists()
        && root.join("alt").exists()
        && root.join("backups/alt").exists()
}

const CITADEL_DIRS: [&str; 6] = [
    "/citadel/registry",
    "/citadel/registry/services",
    "/citadel/cache",
    "/citadel/cache/repos",
    "/citadel/alt",
    "/citadel/backups/alt",
];

pub fn ensure_initialized() -> Result<bool, String> {
    if is_initialized() {
        return Ok(false);
    }

    let repairing = Path::new(CITADEL_ROOT).exists();
    if repairing {
        println!(":: Repairing /citadel structure ...");
    } else {
        println!(":: Initializing /citadel ...");
    }

    if is_root() {
        for dir in CITADEL_DIRS {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
    } else {
        println!("   Need root to create /citadel. Will use sudo.");
        let status = Command::new("sudo")
            .arg("mkdir")
            .arg("-p")
            .args(CITADEL_DIRS)
            .status()
            .map_err(|e| format!("sudo mkdir failed: {}", e))?;
        if !status.success() {
            return Err("Failed to create /citadel (sudo mkdir)".to_string());
        }
    }

    if !repairing {
        println!("   ✓ /citadel created");
    }

    let reg = crate::registry::Registry::open();
    let _ = reg.ensure_essential();

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_component_rejects_traversal() {
        assert!(safe_component("firefox").is_ok());
        assert!(safe_component("").is_err());
        assert!(safe_component(".").is_err());
        assert!(safe_component("..").is_err());
        assert!(safe_component("a/b").is_err());
        assert!(safe_component("a\\b").is_err());
    }

    #[test]
    fn safe_join_stays_inside_base() {
        let base = Path::new("/citadel/alt/demo");
        assert_eq!(
            safe_join(base, Path::new("usr/bin/cit")).unwrap(),
            Path::new("/citadel/alt/demo/usr/bin/cit")
        );
        assert!(safe_join(base, Path::new("../escape")).is_err());
        assert!(safe_join(base, Path::new("/etc/passwd")).is_err());
        assert!(safe_join(base, Path::new("a/../../escape")).is_err());
    }

    #[test]
    fn safe_join_allows_curdir() {
        let base = Path::new("/tmp/base");
        assert_eq!(
            safe_join(base, Path::new("./data/./file")).unwrap(),
            Path::new("/tmp/base/data/file")
        );
    }

    #[test]
    fn path_within_handles_relative_symlinks() {
        let base = Path::new("/citadel/alt/pkg");
        assert!(path_within(
            base,
            Path::new("/citadel/alt/pkg/usr/lib/libx.so")
        ));
        assert!(path_within(
            base,
            Path::new("/citadel/alt/pkg/usr/bin/../lib/libx.so")
        ));
        assert!(!path_within(
            base,
            Path::new("/citadel/alt/pkg/../../etc/passwd")
        ));
        assert!(!path_within(base, Path::new("/etc/passwd")));
    }
}
