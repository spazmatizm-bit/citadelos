//! PKGBUILD builds.
//!
//! PKGBUILDs are bash recipes (`prepare` / `build` / `package`) that install
//! into `$pkgdir`.  CIT runs them with a makepkg-shaped environment and
//! packages the result as a `.citpkg`.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use colored::*;

use super::sinstall::{BuildOptions, BuildResult};

/// Metadata extracted from a PKGBUILD without running the build.
#[derive(Debug, Clone, Default)]
pub struct PkgMeta {
    pub name: String,
    pub version: String,
    pub release: String,
    pub description: String,
    pub homepage: String,
    pub license: String,
    pub install: String,
    pub arch: Vec<String>,
    pub depends: Vec<String>,
    pub makedepends: Vec<String>,
    pub checkdepends: Vec<String>,
    pub provides: Vec<String>,
    pub conflicts: Vec<String>,
    pub options: Vec<String>,
    pub source: Vec<String>,
}

/// Read a PKGBUILD (and its `install=` scriptlet file) in a subshell.
pub fn read_metadata(pkgbuild: &Path) -> Result<PkgMeta, String> {
    let dir = pkgbuild
        .parent()
        .ok_or_else(|| "PKGBUILD has no parent directory".to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("cit-pkgmeta-{}-{}", std::process::id(), stamp));
    let srcdir = tmp.join("src");
    let pkgdir = tmp.join("pkg");
    let meta = tmp.join("meta");
    for d in [&srcdir, &pkgdir, &meta] {
        fs::create_dir_all(d).map_err(|e| format!("cannot create metadata dir: {}", e))?;
    }

    let env_path = tmp.join("pkgbuild_env.sh");
    fs::write(&env_path, include_str!("pkgbuild_env.sh"))
        .map_err(|e| format!("cannot write PKGBUILD env: {}", e))?;

    let script_path = tmp.join("metadata.sh");
    let script = r#"#!/bin/bash
set -o pipefail
srcdir="__SRCDIR__"
pkgdir="__PKGDIR__"
startdir="__STARTDIR__"
source "__ENV__"
source "__PKGBUILD__"
if [ -n "${install:-}" ] && [ -f "$startdir/$install" ]; then
    source "$startdir/$install"
fi
if ! declare -F package >/dev/null && compgen -A function | grep -q '^package_'; then
    echo "PKGBUILD uses split packages (package_*); CIT sinstall does not support split PKGBUILDs yet" >&2
    exit 1
fi
mkdir -p "__META__"
emit() {
    local key=$1
    shift
    printf '%s=' "$key"
    printf '%s\037' "$@"
    printf '\n'
}
emit NAME "${pkgname[0]:-${pkgname:-}}"
emit VERSION "${pkgver-}"
emit RELEASE "${pkgrel-}"
emit DESCRIPTION "${pkgdesc-}"
emit HOMEPAGE "${url-}"
emit LICENSE "${license[@]}"
emit INSTALL "${install-}"
emit ARCH "${arch[@]}"
emit DEPENDS "${depends[@]}"
emit MAKEDEPENDS "${makedepends[@]}"
emit CHECKDEPENDS "${checkdepends[@]}"
emit PROVIDES "${provides[@]}"
emit CONFLICTS "${conflicts[@]}"
emit OPTIONS "${options[@]}"
emit SOURCE "${source[@]}"
"#;
    let script = script
        .replace("__SRCDIR__", &srcdir.to_string_lossy())
        .replace("__PKGDIR__", &pkgdir.to_string_lossy())
        .replace("__STARTDIR__", &dir.to_string_lossy())
        .replace("__ENV__", &env_path.to_string_lossy())
        .replace("__PKGBUILD__", &pkgbuild.to_string_lossy())
        .replace("__META__", &meta.to_string_lossy());
    fs::write(&script_path, script).map_err(|e| format!("cannot write metadata script: {}", e))?;

    let output = Command::new("bash")
        .arg(&script_path)
        .current_dir(dir)
        .env("CARCH", crate::arch::arch())
        .env(
            "CHOST",
            format!("{}-pc-linux-gnu", crate::arch::canonical()),
        )
        .env("CFLAGS", "-O2 -pipe")
        .env("CXXFLAGS", "-O2 -pipe")
        .env("LDFLAGS", "")
        .output()
        .map_err(|e| format!("cannot read PKGBUILD metadata: {}", e))?;
    let _ = fs::remove_dir_all(&tmp);

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "cannot read PKGBUILD metadata{}",
            if err.trim().is_empty() {
                String::new()
            } else {
                format!(": {}", err.trim())
            }
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_metadata_output(&stdout))
}

fn parse_metadata_output(output: &str) -> PkgMeta {
    let mut meta = PkgMeta::default();
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let values: Vec<String> = value
            .split('\u{1f}')
            .filter(|v| !v.is_empty())
            .map(|v| v.trim().to_string())
            .collect();
        let first = values.first().cloned().unwrap_or_default();
        match key {
            "NAME" => meta.name = first,
            "VERSION" => meta.version = first,
            "RELEASE" => meta.release = first,
            "DESCRIPTION" => meta.description = first,
            "HOMEPAGE" => meta.homepage = first,
            "LICENSE" => meta.license = first,
            "INSTALL" => meta.install = first,
            "ARCH" => meta.arch = values,
            "DEPENDS" => meta.depends = values,
            "MAKEDEPENDS" => meta.makedepends = values,
            "CHECKDEPENDS" => meta.checkdepends = values,
            "PROVIDES" => meta.provides = values,
            "CONFLICTS" => meta.conflicts = values,
            "OPTIONS" => meta.options = values,
            "SOURCE" => meta.source = values,
            _ => {}
        }
    }
    meta
}

pub fn build(pkgbuild: &Path, opts: &BuildOptions) -> Result<BuildResult, String> {
    let dir = pkgbuild
        .parent()
        .ok_or_else(|| "PKGBUILD has no parent directory".to_string())?;
    let metadata = read_metadata(pkgbuild)?;
    let fallback_name = if metadata.name.is_empty() {
        dir.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("source")
            .to_string()
    } else {
        metadata.name.clone()
    };
    let workdir = opts.workdir_for(&fallback_name);
    if workdir.exists() {
        fs::remove_dir_all(&workdir).map_err(|e| format!("cannot clear build dir: {}", e))?;
    }

    let pkg_root = workdir.join("pkg");
    let pkgdir = pkg_root.join("data");
    let srcdir = workdir.join("src");
    let meta = workdir.join("meta");
    for d in [&pkgdir, &srcdir, &meta] {
        fs::create_dir_all(d).map_err(|e| format!("cannot create build dir: {}", e))?;
    }

    let env_path = workdir.join("pkgbuild_env.sh");
    fs::write(&env_path, include_str!("pkgbuild_env.sh"))
        .map_err(|e| format!("cannot write PKGBUILD env: {}", e))?;

    let driver = workdir.join("build.sh");
    let driver_content = driver_script(pkgbuild, &env_path, dir, &srcdir, &pkgdir, &meta);
    fs::write(&driver, driver_content).map_err(|e| format!("cannot write build driver: {}", e))?;

    let pkgbuild_content =
        fs::read_to_string(pkgbuild).map_err(|e| format!("cannot read PKGBUILD: {}", e))?;
    let install_content = if metadata.install.is_empty() {
        String::new()
    } else {
        fs::read_to_string(dir.join(&metadata.install)).unwrap_or_default()
    };
    let env_content = include_str!("pkgbuild_env.sh").to_string();
    let chost = format!("{}-pc-linux-gnu", crate::arch::canonical());

    let mut command = Command::new("bash");
    command
        .arg(&driver)
        .current_dir(dir)
        .env("CIT_PKGBUILD_ENV", &env_path)
        .env("CIT_PKGBUILD_FILE", pkgbuild)
        .env("CIT_META", &meta)
        .env("CARCH", crate::arch::arch())
        .env("CHOST", &chost)
        .env("CFLAGS", "-O2 -pipe")
        .env("CXXFLAGS", "-O2 -pipe")
        .env("LDFLAGS", "")
        .env("MAKEFLAGS", format!("-j{}", opts.jobs.max(1)));

    println!(
        "\n{} building {} from PKGBUILD {}",
        "::".blue().bold(),
        fallback_name.cyan(),
        pkgbuild.display()
    );
    let status = command
        .status()
        .map_err(|e| format!("cannot run PKGBUILD: {}", e))?;
    if !status.success() {
        return Err(format!(
            "PKGBUILD build failed with status {} (build tree: {})",
            status,
            workdir.display()
        ));
    }

    let name = {
        let n = read_meta(&meta, "NAME");
        if n.is_empty() {
            fallback_name
        } else {
            n
        }
    };
    let version = {
        let v = read_meta(&meta, "VERSION");
        if v.is_empty() {
            "1.0".to_string()
        } else {
            v
        }
    };
    let release = {
        let r = read_meta(&meta, "RELEASE");
        if r.is_empty() {
            "1".to_string()
        } else {
            r
        }
    };
    let description = read_meta(&meta, "DESCRIPTION");
    let homepage = read_meta(&meta, "HOMEPAGE");
    let license = read_meta(&meta, "LICENSE");
    let runtime_deps = read_meta(&meta, "DEPENDS")
        .lines()
        .filter_map(clean_dep)
        .collect();

    let mut hooks = Vec::new();
    let phases = [
        ("pre-install", "pre_install", 1),
        ("post-install", "post_install", 1),
        ("pre-upgrade", "pre_upgrade", 2),
        ("post-upgrade", "post_upgrade", 2),
        ("pre-remove", "pre_remove", 1),
        ("post-remove", "post_remove", 1),
    ];
    for (phase, function, argc) in phases {
        if !meta.join(function).exists() {
            continue;
        }
        let args = if argc == 2 {
            "\"${CIT_PKG_VERSION:-}\" \"${CIT_OLD_VERSION:-}\""
        } else {
            "\"${CIT_PKG_VERSION:-}\""
        };
        hooks.push((
            phase.to_string(),
            generate_hook(
                function,
                args,
                &env_content,
                &pkgbuild_content,
                &install_content,
            ),
        ));
    }

    Ok(BuildResult {
        name,
        version,
        release,
        license,
        description,
        homepage,
        source: pkgbuild.to_string_lossy().to_string(),
        runtime_deps,
        pkg_root,
        hooks,
        workdir,
    })
}

fn driver_script(
    pkgbuild: &Path,
    env: &Path,
    startdir: &Path,
    srcdir: &Path,
    pkgdir: &Path,
    meta: &Path,
) -> String {
    let template = r#"#!/bin/bash
set -o pipefail
srcdir="__SRCDIR__"
pkgdir="__PKGDIR__"
startdir="__STARTDIR__"
source "__ENV__"
source "__PKGBUILD__"
if [ -n "${install:-}" ] && [ -f "$startdir/$install" ]; then
    source "$startdir/$install"
fi
if ! declare -F package >/dev/null && compgen -A function | grep -q '^package_'; then
    echo "PKGBUILD uses split packages (package_*); CIT sinstall does not support split PKGBUILDs yet" >&2
    exit 1
fi

mkdir -p "$srcdir" "$pkgdir" "__META__"
printf '%s' "${pkgname[0]:-${pkgname:-}}" > "__META__/NAME"
printf '%s' "${pkgver-}" > "__META__/VERSION"
printf '%s' "${pkgrel-}" > "__META__/RELEASE"
printf '%s' "${pkgdesc-}" > "__META__/DESCRIPTION"
printf '%s' "${url-}" > "__META__/HOMEPAGE"
printf '%s' "${license[0]:-${license:-}}" > "__META__/LICENSE"
printf '%s' "${install-}" > "__META__/INSTALL"
printf '%s\n' "${depends[@]}" > "__META__/DEPENDS"
printf '%s\n' "${makedepends[@]}" > "__META__/MAKEDEPENDS"
printf '%s\n' "${checkdepends[@]}" > "__META__/CHECKDEPENDS"
printf '%s\n' "${provides[@]}" > "__META__/PROVIDES"

for entry in "${source[@]}"; do
    name=${entry%%::*}
    if [ "$name" = "$entry" ]; then
        name=${entry##*/}
        url=$entry
    else
        url=${entry#*::}
    fi
    case "$url" in
        git+*)
            [ -d "$srcdir/$name" ] || git clone --depth 1 "${url#git+}" "$srcdir/$name" || exit 1
            ;;
        file://*)
            cp -a "${url#file://}" "$srcdir/$name" || exit 1
            ;;
        http://*|https://*|ftp://*)
            [ -f "$srcdir/$name" ] || curl -fL --retry 3 -o "$srcdir/$name" "$url" || exit 1
            ;;
        *)
            [ -e "$url" ] && cp -a "$url" "$srcdir/$name"
            ;;
    esac
done

verify_source_sums() {
    local arr idx sum name entry expected actual
    for arr in md5sums sha1sums sha256sums sha512sums b2sums; do
        eval "local -a sums=(\"\${${arr}[@]}\")"
        [ ${#sums[@]} -eq 0 ] && continue
        idx=0
        for entry in "${source[@]}"; do
            name=${entry%%::*}
            if [ "$name" = "$entry" ]; then
                name=${entry##*/}
                name=${name%%\?*}
            fi
            expected=${sums[$idx]:-}
            idx=$((idx + 1))
            [ -z "$expected" ] && continue
            [ "$expected" = "SKIP" ] && continue
            [ -d "$srcdir/$name" ] && continue
            [ -f "$srcdir/$name" ] || continue
            case "$arr" in
                md5sums)    actual=$(md5sum "$srcdir/$name" | cut -d' ' -f1) ;;
                sha1sums)   actual=$(sha1sum "$srcdir/$name" | cut -d' ' -f1) ;;
                sha256sums) actual=$(sha256sum "$srcdir/$name" | cut -d' ' -f1) ;;
                sha512sums) actual=$(sha512sum "$srcdir/$name" | cut -d' ' -f1) ;;
                b2sums)     actual=$(b2sum "$srcdir/$name" | cut -d' ' -f1) ;;
            esac
            if [ "$actual" != "$expected" ]; then
                echo "checksum mismatch for $name ($arr): expected $expected, got $actual" >&2
                return 1
            fi
        done
    done
}
verify_source_sums || exit 1

for f in "$srcdir"/*; do
    [ -f "$f" ] || continue
    case "$f" in
        *.tar.gz|*.tgz)   tar -xzf "$f" -C "$srcdir" || exit 1 ;;
        *.tar.bz2|*.tbz2) tar -xjf "$f" -C "$srcdir" || exit 1 ;;
        *.tar.xz|*.txz)   tar -xJf "$f" -C "$srcdir" || exit 1 ;;
        *.tar.zst|*.tzst) tar --zstd -xf "$f" -C "$srcdir" || exit 1 ;;
        *.zip)            unzip -q "$f" -d "$srcdir" || exit 1 ;;
        *.tar)            tar -xf "$f" -C "$srcdir" || exit 1 ;;
    esac
done

cd "$srcdir" || exit 1
if declare -F prepare >/dev/null; then ( set -e; prepare ) || exit 1; fi

# VCS packages refresh pkgver() after prepare, before build/package.
if declare -F pkgver >/dev/null; then
    newver=$(pkgver) || exit 1
    if [ -n "$newver" ]; then
        pkgver=$newver
        printf '%s' "$pkgver" > "__META__/VERSION"
    fi
fi

if declare -F build >/dev/null; then ( set -e; build ) || exit 1; fi
if declare -F package >/dev/null; then
    ( set -e; package ) || exit 1
else
    if compgen -A function | grep -q '^package_'; then
        echo "PKGBUILD uses split packages (package_*); CIT sinstall does not support split PKGBUILDs yet" >&2
    else
        echo "PKGBUILD has no package() function" >&2
    fi
    exit 1
fi

for f in pre_install post_install pre_upgrade post_upgrade pre_remove post_remove; do
    if declare -F "$f" >/dev/null; then : > "__META__/$f"; fi
done
"#;
    template
        .replace("__SRCDIR__", &srcdir.to_string_lossy())
        .replace("__PKGDIR__", &pkgdir.to_string_lossy())
        .replace("__STARTDIR__", &startdir.to_string_lossy())
        .replace("__ENV__", &env.to_string_lossy())
        .replace("__PKGBUILD__", &pkgbuild.to_string_lossy())
        .replace("__META__", &meta.to_string_lossy())
}

fn generate_hook(
    function: &str,
    args: &str,
    env_content: &str,
    pkgbuild_content: &str,
    install_content: &str,
) -> String {
    let template = r#"#!/bin/bash
export CIT_INSTALL_DIR="${CIT_INSTALL_DIR:-/}"
export pkgdir="$CIT_INSTALL_DIR"
export srcdir="$CIT_INSTALL_DIR"
export startdir="$CIT_INSTALL_DIR"
export CARCH="__ARCH__"
__ENV__
__PKGBUILD__
__INSTALL__
if declare -F __FUNCTION__ >/dev/null; then __FUNCTION__ __ARGS__; fi
"#;
    template
        .replace("__ARCH__", crate::arch::arch())
        .replace("__ENV__", env_content)
        .replace("__PKGBUILD__", pkgbuild_content)
        .replace("__INSTALL__", install_content)
        .replace("__FUNCTION__", function)
        .replace("__ARGS__", args)
}

fn read_meta(meta: &Path, key: &str) -> String {
    fs::read_to_string(meta.join(key))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn clean_dep(line: &str) -> Option<String> {
    crate::source::clean_aur_atom(line)
}

/// Read the dependency list from an already-parsed PKGBUILD.
pub fn runtime_dependencies(meta: &PkgMeta) -> Vec<String> {
    let mut deps: Vec<String> = Vec::new();
    for raw in meta
        .depends
        .iter()
        .chain(meta.makedepends.iter())
        .chain(meta.checkdepends.iter())
    {
        if let Some(dep) = clean_dep(raw) {
            if !deps.contains(&dep) {
                deps.push(dep);
            }
        }
    }
    deps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_arch_dependency_atoms() {
        assert_eq!(clean_dep("glibc").as_deref(), Some("glibc"));
        assert_eq!(clean_dep("libfoo>=2.0").as_deref(), Some("libfoo"));
        assert_eq!(clean_dep("libbar:1.0").as_deref(), Some("libbar"));
        assert_eq!(clean_dep(""), None);
    }

    #[test]
    fn parses_metadata_fields() {
        let meta = parse_metadata_output(
            "NAME=hello\nVERSION=2.12.3\nRELEASE=1\nDEPENDS=glibc\u{1f}gcc-libs\n",
        );
        assert_eq!(meta.name, "hello");
        assert_eq!(meta.version, "2.12.3");
        assert_eq!(meta.release, "1");
        assert_eq!(meta.depends, vec!["glibc", "gcc-libs"]);
    }
}
