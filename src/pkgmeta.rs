use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Read the installed version of a package directory.
///
/// Supports the three metadata layouts CIT understands: `.citpkg` manifests,
/// Arch `.PKGINFO` and Debian `DEBIAN/control`.
pub fn read_version(pkg_dir: &Path) -> Option<String> {
    let citpkg = pkg_dir.join("CITPKG");
    if let Ok(content) = fs::read_to_string(&citpkg) {
        if let Ok(manifest) = toml::from_str::<toml::Value>(&content) {
            if let Some(package) = manifest.get("package") {
                let version = package
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                let release = package
                    .get("release")
                    .and_then(|v| v.as_str())
                    .unwrap_or("1");
                return Some(format!("{}-{}", version, release));
            }
        }
    }

    let pkginfo = pkg_dir.join(".PKGINFO");
    if let Ok(content) = fs::read_to_string(&pkginfo) {
        for line in content.lines() {
            if let Some(v) = line.strip_prefix("pkgver = ") {
                return Some(v.trim().to_string());
            }
        }
    }

    let control = pkg_dir.join("DEBIAN/control");
    if let Ok(content) = fs::read_to_string(&control) {
        for line in content.lines() {
            if let Some(v) = line.strip_prefix("Version: ") {
                return Some(v.trim().to_string());
            }
        }
    }

    None
}

/// Installed version of a package directory.
///
/// Debian metadata (`DEBIAN/control`) is not kept inside installed trees, so
/// fall back to the `.cit-installed` marker that every successful install
/// writes: `<name>-<version>\n<repo>`.
pub fn installed_version(pkg_dir: &Path) -> Option<String> {
    if let Some(version) = read_version(pkg_dir) {
        return Some(version);
    }
    let name = pkg_dir.file_name()?.to_str()?;
    let text = fs::read_to_string(pkg_dir.join(".cit-installed")).ok()?;
    let first = text.lines().next()?.trim();
    let version = first.strip_prefix(name)?.strip_prefix('-')?;
    if version.is_empty() {
        None
    } else {
        Some(version.to_string())
    }
}

/// Read runtime dependencies from `.PKGINFO` or `DEBIAN/control`.
pub fn read_dependencies(pkg_dir: &Path) -> Vec<String> {
    let mut deps = Vec::new();
    let mut seen = HashSet::new();

    let mut push = |name: &str| {
        let name = name.trim();
        if name.is_empty() || name.starts_with('$') {
            return;
        }
        if seen.insert(name.to_string()) {
            deps.push(name.to_string());
        }
    };

    let pkginfo = pkg_dir.join(".PKGINFO");
    if let Ok(content) = fs::read_to_string(&pkginfo) {
        for line in content.lines() {
            if let Some(v) = line.strip_prefix("depend = ") {
                let name = v.split_whitespace().next().unwrap_or(v);
                let name = name.split(['>', '<', '=']).next().unwrap_or(name);
                push(name);
            }
        }
    }

    let control = pkg_dir.join("DEBIAN/control");
    if let Ok(content) = fs::read_to_string(&control) {
        for line in content.lines() {
            if let Some(v) = line.strip_prefix("Depends: ") {
                for dep in v.split(',') {
                    let name = dep.split_whitespace().next().unwrap_or("").trim();
                    let name = name.split('(').next().unwrap_or(name).trim();
                    push(name);
                }
            }
        }
    }

    // Formats whose metadata is not kept in the installed tree (RPM, APK,
    // XBPS) get their dependencies persisted by the installer instead.
    let stored = pkg_dir.join(".cit/depends");
    if let Ok(content) = fs::read_to_string(&stored) {
        for line in content.lines() {
            push(line);
        }
    }

    deps
}

/// Persist runtime dependencies for formats whose archive metadata is not
/// kept after installation. Read back by [`read_dependencies`].
pub fn write_dependencies(pkg_dir: &Path, deps: &[String]) {
    if deps.is_empty() {
        return;
    }
    let dir = pkg_dir.join(".cit");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut content = String::new();
    for dep in deps {
        if !dep.trim().is_empty() {
            content.push_str(dep.trim());
            content.push('\n');
        }
    }
    let _ = fs::write(dir.join("depends"), content);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cit-pkgmeta-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_arch_metadata() {
        let dir = temp_dir("arch");
        let mut f = fs::File::create(dir.join(".PKGINFO")).unwrap();
        writeln!(f, "pkgver = 1.2.3-1").unwrap();
        writeln!(f, "depend = glibc").unwrap();
        writeln!(f, "depend = libfoo>=2.0").unwrap();

        assert_eq!(read_version(&dir).as_deref(), Some("1.2.3-1"));
        assert_eq!(read_dependencies(&dir), vec!["glibc", "libfoo"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stored_dependencies_round_trip() {
        let dir = temp_dir("stored-deps");
        write_dependencies(&dir, &["musl".to_string(), "zlib".to_string()]);

        assert_eq!(read_dependencies(&dir), vec!["musl", "zlib"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_citpkg_metadata() {
        let dir = temp_dir("citpkg");
        fs::write(
            dir.join("CITPKG"),
            "[package]\nname = \"demo\"\nversion = \"2.0\"\nrelease = \"3\"\n",
        )
        .unwrap();

        assert_eq!(read_version(&dir).as_deref(), Some("2.0-3"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn installed_marker_supplies_the_version() {
        let base = temp_dir("marker");
        let dir = base.join("ca-certificates");
        fs::create_dir_all(dir.join("usr/sbin")).unwrap();
        fs::write(
            dir.join(".cit-installed"),
            "ca-certificates-20250419\ndebian/stable\n",
        )
        .unwrap();

        assert_eq!(read_version(&dir), None);
        assert_eq!(installed_version(&dir).as_deref(), Some("20250419"));

        // A directory whose marker does not start with its own name is left
        // alone instead of guessing.
        let other = base.join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join(".cit-installed"), "pkg-1.0\nrepo\n").unwrap();
        assert_eq!(installed_version(&other), None);

        let _ = fs::remove_dir_all(&base);
    }
}
