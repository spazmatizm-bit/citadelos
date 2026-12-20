//! Ebuild builds.
//!
//! Ebuilds are bash programs written against the Portage API.  CIT provides a
//! Portage-shaped environment (`ebuild_env.sh` plus a bundled eclass set) and
//! runs the standard phase sequence into an image directory, which is then
//! packaged as a normal `.citpkg`.
//!
//! The same driver is run twice:
//!   1. with `CIT_META_ONLY=1`, to read `SRC_URI`, dependencies and USE flags;
//!   2. for the real build, after CIT has downloaded and verified distfiles.
//!
//! Keeping metadata extraction in the ebuild's own shell means USE
//! conditionals, `inherit` and variable expansion behave exactly as they do
//! during the build.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha512};

use super::eclasses;
use super::sinstall::{BuildOptions, BuildResult};

/// Metadata read from an ebuild without running any build phase.
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct EbuildMeta {
    pub description: String,
    pub homepage: String,
    pub license: String,
    pub slot: String,
    pub keywords: String,
    pub iuse: String,
    pub restrict: String,
    pub properties: String,
    pub src_uri: String,
    /// Raw atoms, category included (`dev-libs/foo`).
    pub depend: Vec<String>,
    pub rdep: Vec<String>,
    pub bdepend: Vec<String>,
    pub pdepend: Vec<String>,
    pub idepend: Vec<String>,
    /// Final USE set after `+flag` IUSE defaults.
    pub use_flags: HashSet<String>,
}

impl EbuildMeta {
    /// Runtime dependencies as bare package names.
    pub fn runtime_deps(&self) -> Vec<String> {
        self.runtime_dep_atoms()
            .into_iter()
            .filter_map(|atom| crate::source::clean_gentoo_atom(&atom))
            .collect()
    }

    /// Runtime dependencies with their category (`dev-libs/foo`).
    pub fn runtime_dep_atoms(&self) -> Vec<String> {
        let mut out = Vec::new();
        for atom in self.rdep.iter().chain(self.pdepend.iter()) {
            if let Some(name) = crate::source::clean_gentoo_atom_full(atom) {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }

    /// Build-time dependencies with their category (`dev-libs/foo`).
    pub fn build_dep_atoms(&self) -> Vec<String> {
        let mut out = Vec::new();
        for atom in self.depend.iter().chain(self.bdepend.iter()) {
            if let Some(name) = crate::source::clean_gentoo_atom_full(atom) {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }
}

/// One `SRC_URI` entry after USE-condition evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceItem {
    pub url: String,
    pub rename: Option<String>,
}

struct Layout {
    workdir: PathBuf,
    pkg_root: PathBuf,
    data: PathBuf,
    work: PathBuf,
    dist: PathBuf,
    temp: PathBuf,
    meta: PathBuf,
    eclass_bundled: PathBuf,
    eclass_dir: PathBuf,
    env_path: PathBuf,
    driver: PathBuf,
    pn: String,
    pv: String,
    pr: String,
    pvr: String,
    p: String,
    pf: String,
    category: String,
    initial_use: Vec<String>,
}

/// Read metadata for an ebuild using a throw-away directory.
pub fn read_metadata(
    ebuild_path: &Path,
    eclass_dir: Option<&Path>,
    use_flags: &[String],
) -> Result<EbuildMeta, String> {
    let pn = ebuild_package_name(ebuild_path);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base =
        std::env::temp_dir().join(format!("cit-ebuild-meta-{}-{}", std::process::id(), stamp));
    let result = (|| {
        let layout = make_layout(ebuild_path, &base, eclass_dir, use_flags)?;
        metadata_from_layout(&layout, ebuild_path)
    })();
    let _ = fs::remove_dir_all(&base);
    result.map_err(|e| format!("{}: {}", pn, e))
}

pub fn build(ebuild_path: &Path, opts: &BuildOptions) -> Result<BuildResult, String> {
    let pn = ebuild_package_name(ebuild_path);
    let base = opts.workdir_for(&pn);
    let layout = make_layout(
        ebuild_path,
        &base,
        opts.eclass_dir.as_deref(),
        &opts.use_flags,
    )?;

    // 1. Metadata pass: SRC_URI, deps, final USE.
    let meta = metadata_from_layout(&layout, ebuild_path)?;

    // 2. Fetch and verify distfiles before running the recipe.
    fetch_sources(&layout, ebuild_path, &meta, opts)?;

    // 3. Real build.
    run_driver(&layout, ebuild_path, false, true, opts.test, opts.jobs)?;

    let description = read_meta(&layout.meta, "DESCRIPTION");
    let homepage = read_meta(&layout.meta, "HOMEPAGE");
    let license = read_meta(&layout.meta, "LICENSE");
    let runtime_deps = meta.runtime_deps();

    // Keep the eclasses the ebuild inherited next to the package so pkg_*
    // hooks can source them after the build tree is gone.
    let hook_eclass_dir = layout.data.join("usr/share/cit/eclass");
    let sources: Vec<&Path> = vec![&layout.eclass_dir, &layout.eclass_bundled];
    if let Ok(used) = fs::read_to_string(layout.meta.join("eclasses")) {
        for name in used.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let _ = eclasses::copy_from(&sources, name, &hook_eclass_dir);
        }
    }

    let ebuild_content =
        fs::read_to_string(ebuild_path).map_err(|e| format!("cannot read ebuild: {}", e))?;
    let env_content = include_str!("ebuild_env.sh").to_string();
    let cit_bin = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "cit".to_string());

    let mut hooks = Vec::new();
    for phase in ["pre-install", "post-install", "pre-remove", "post-remove"] {
        let ebuild_phase = match phase {
            "pre-install" => "pkg_preinst",
            "post-install" => "pkg_postinst",
            "pre-remove" => "pkg_prerm",
            "post-remove" => "pkg_postrm",
            _ => continue,
        };
        if layout.meta.join(ebuild_phase).exists() {
            hooks.push((
                phase.to_string(),
                generate_hook(
                    ebuild_phase,
                    &env_content,
                    &ebuild_content,
                    &cit_bin,
                    &layout.category,
                    &layout.pn,
                    &layout.pv,
                    &layout.pr,
                    &layout.pvr,
                    &layout.p,
                    &layout.pf,
                ),
            ));
        }
    }

    Ok(BuildResult {
        name: layout.pn.clone(),
        version: layout.pv.clone(),
        release: if layout.pr == "r0" {
            "1".to_string()
        } else {
            layout.pr.trim_start_matches('r').to_string()
        },
        license,
        description,
        homepage,
        source: ebuild_path.to_string_lossy().to_string(),
        runtime_deps,
        pkg_root: layout.pkg_root.clone(),
        hooks,
        workdir: layout.workdir.clone(),
    })
}

fn make_layout(
    ebuild_path: &Path,
    base: &Path,
    external_eclass: Option<&Path>,
    use_flags: &[String],
) -> Result<Layout, String> {
    let stem = ebuild_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "ebuild has no file name".to_string())?;
    let pkg_dir = ebuild_path
        .parent()
        .ok_or_else(|| "ebuild has no parent directory".to_string())?;
    let dir_name = pkg_dir.file_name().and_then(|n| n.to_str()).unwrap_or(stem);
    let category = pkg_dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("app-misc")
        .to_string();

    let (pn, pv, pr) = split_stem(stem, dir_name);
    let pvr = if pr == "r0" {
        pv.clone()
    } else {
        format!("{}-{}", pv, pr)
    };
    let p = format!("{}-{}", pn, pv);
    let pf = format!("{}-{}", pn, pvr);

    if base.exists() {
        fs::remove_dir_all(base).map_err(|e| format!("cannot clear build dir: {}", e))?;
    }
    let pkg_root = base.join("pkg");
    let data = pkg_root.join("data");
    let work = base.join("work");
    let dist = base.join("distfiles");
    let temp = base.join("temp");
    let meta = base.join("meta");
    let eclass_bundled = base.join("eclass");
    for dir in [&data, &work, &dist, &temp, &meta, &eclass_bundled] {
        fs::create_dir_all(dir).map_err(|e| format!("cannot create build dir: {}", e))?;
    }
    eclasses::materialize(&eclass_bundled)?;
    let eclass_dir = external_eclass
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| eclass_bundled.clone());

    let env_path = base.join("ebuild_env.sh");
    fs::write(&env_path, include_str!("ebuild_env.sh"))
        .map_err(|e| format!("cannot write ebuild env: {}", e))?;

    let driver = base.join("build.sh");
    let driver_content = build_driver(ebuild_path, &env_path, &meta, &work, &p);
    fs::write(&driver, driver_content).map_err(|e| format!("cannot write build driver: {}", e))?;

    Ok(Layout {
        workdir: base.to_path_buf(),
        pkg_root,
        data,
        work,
        dist,
        temp,
        meta,
        eclass_bundled,
        eclass_dir,
        env_path,
        driver,
        pn,
        pv,
        pr,
        pvr,
        p,
        pf,
        category,
        initial_use: use_flags.to_vec(),
    })
}

fn metadata_from_layout(layout: &Layout, ebuild: &Path) -> Result<EbuildMeta, String> {
    run_driver(layout, ebuild, true, false, false, 1)?;

    let use_flags: HashSet<String> = read_meta(&layout.meta, "USE")
        .split_whitespace()
        .map(str::to_string)
        .collect();

    let raw = |key: &str| parse_gentoo_deps_raw(&read_meta(&layout.meta, key), &use_flags);

    Ok(EbuildMeta {
        description: read_meta(&layout.meta, "DESCRIPTION"),
        homepage: read_meta(&layout.meta, "HOMEPAGE"),
        license: read_meta(&layout.meta, "LICENSE"),
        slot: read_meta(&layout.meta, "SLOT"),
        keywords: read_meta(&layout.meta, "KEYWORDS"),
        iuse: read_meta(&layout.meta, "IUSE"),
        restrict: read_meta(&layout.meta, "RESTRICT"),
        properties: read_meta(&layout.meta, "PROPERTIES"),
        src_uri: read_meta(&layout.meta, "SRC_URI"),
        depend: raw("DEPEND"),
        rdep: raw("RDEPEND"),
        bdepend: raw("BDEPEND"),
        pdepend: raw("PDEPEND"),
        idepend: raw("IDEPEND"),
        use_flags,
    })
}

fn run_driver(
    layout: &Layout,
    ebuild: &Path,
    meta_only: bool,
    sources_prefetched: bool,
    run_tests: bool,
    jobs: usize,
) -> Result<(), String> {
    let cit_bin = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "cit".to_string());
    let chost = format!("{}-pc-linux-gnu", crate::arch::canonical());

    let mut command = Command::new("bash");
    command
        .arg(&layout.driver)
        .current_dir(&layout.workdir)
        .env("CIT_EBUILD_ENV", &layout.env_path)
        .env("CIT_EBUILD_FILE", ebuild)
        .env("CIT_META", &layout.meta)
        .env("CIT_BIN", &cit_bin)
        .env("CIT_META_ONLY", if meta_only { "1" } else { "0" })
        .env(
            "CIT_SOURCES_PREFETCHED",
            if sources_prefetched { "1" } else { "0" },
        )
        .env("CIT_RUN_TESTS", if run_tests { "1" } else { "0" })
        .env("D", &layout.data)
        .env("ED", &layout.data)
        .env("ROOT", "/")
        .env("EROOT", "/")
        .env("EPREFIX", "")
        .env("WORKDIR", &layout.work)
        .env("S", layout.work.join(&layout.p))
        .env("T", &layout.temp)
        .env("DISTDIR", &layout.dist)
        .env(
            "FILESDIR",
            ebuild.parent().unwrap_or(Path::new(".")).join("files"),
        )
        .env("ECLASSDIR", &layout.eclass_dir)
        .env("CIT_ECLASSDIR", &layout.eclass_bundled)
        .env("CATEGORY", &layout.category)
        .env("PN", &layout.pn)
        .env("PV", &layout.pv)
        .env("PR", &layout.pr)
        .env("PVR", &layout.pvr)
        .env("P", &layout.p)
        .env("PF", &layout.pf)
        .env("EBUILD", ebuild)
        .env("ARCH", crate::arch::canonical())
        .env("CHOST", &chost)
        .env("CBUILD", &chost)
        .env("CTARGET", &chost)
        .env("CFLAGS", "-O2 -pipe")
        .env("CXXFLAGS", "-O2 -pipe")
        .env("LDFLAGS", "")
        .env("MAKEOPTS", format!("-j{}", jobs.max(1)))
        .env("USE", layout.initial_use.join(" "));

    let status = command
        .status()
        .map_err(|e| format!("cannot run ebuild: {}", e))?;
    if !status.success() {
        return Err(format!(
            "ebuild {} failed with status {} (build tree: {})",
            if meta_only { "metadata pass" } else { "build" },
            status,
            layout.workdir.display()
        ));
    }
    Ok(())
}

fn build_driver(ebuild: &Path, env: &Path, meta: &Path, work: &Path, p: &str) -> String {
    let template = r#"#!/bin/bash
set -o pipefail
source "__ENV__"
source "__EBUILD__"

mkdir -p "__META__" "$D"
printf '%s' "${DESCRIPTION-}" > "__META__/DESCRIPTION"
printf '%s' "${HOMEPAGE-}" > "__META__/HOMEPAGE"
printf '%s' "${LICENSE-}" > "__META__/LICENSE"
printf '%s' "${SLOT-}" > "__META__/SLOT"
printf '%s' "${KEYWORDS-}" > "__META__/KEYWORDS"
printf '%s' "${IUSE-}" > "__META__/IUSE"
printf '%s' "${RESTRICT-}" > "__META__/RESTRICT"
printf '%s' "${PROPERTIES-}" > "__META__/PROPERTIES"
printf '%s' "${RDEPEND-}" > "__META__/RDEPEND"
printf '%s' "${DEPEND-}" > "__META__/DEPEND"
printf '%s' "${BDEPEND-}" > "__META__/BDEPEND"
printf '%s' "${PDEPEND-}" > "__META__/PDEPEND"
printf '%s' "${IDEPEND-}" > "__META__/IDEPEND"
printf '%s' "${SRC_URI-}" > "__META__/SRC_URI"

A=${A:-$(src_uri_names)}
: "${S:=__WORKDIR__/__P__}"

# Apply IUSE defaults (`+flag`) before any phase runs.
for f in ${IUSE:-}; do
    case "$f" in
        +*)
            flag=${f#+}
            case " $USE " in
                *" $flag "*) ;;
                *) USE="$USE $flag" ;;
            esac
            ;;
    esac
done
export USE
printf '%s' "$USE" > "__META__/USE"
printf '%s' "$A" > "__META__/A"

if [ "${CIT_META_ONLY:-0}" = 1 ]; then
    exit 0
fi

run_phase pkg_setup || exit 1
run_phase src_unpack || exit 1
mkdir -p "$S" && cd "$S" || exit 1
run_phase src_prepare || exit 1
run_phase src_configure || exit 1
run_phase src_compile || exit 1
if [ "${CIT_RUN_TESTS:-0}" = 1 ]; then
    run_phase src_test || exit 1
fi
run_phase src_install || exit 1

for phase in pkg_preinst pkg_postinst pkg_prerm pkg_postrm; do
    if declare -F "$phase" >/dev/null; then : > "__META__/$phase"; fi
done
"#;
    template
        .replace("__ENV__", &env.to_string_lossy())
        .replace("__EBUILD__", &ebuild.to_string_lossy())
        .replace("__META__", &meta.to_string_lossy())
        .replace("__WORKDIR__", &work.to_string_lossy())
        .replace("__P__", p)
}

fn fetch_sources(
    layout: &Layout,
    ebuild: &Path,
    meta: &EbuildMeta,
    opts: &BuildOptions,
) -> Result<(), String> {
    let items = parse_src_uri(&meta.src_uri, &meta.use_flags);
    if items.is_empty() {
        return Ok(());
    }

    let manifest_path = opts.manifest.clone().or_else(|| {
        let candidate = ebuild.parent()?.join("Manifest");
        if candidate.is_file() {
            Some(candidate)
        } else {
            None
        }
    });
    let manifest = manifest_path
        .as_deref()
        .map(read_manifest)
        .unwrap_or_default();

    fs::create_dir_all(&layout.dist).map_err(|e| format!("cannot create DISTDIR: {}", e))?;

    for item in items {
        let name = source_name(&item);
        let dest = layout.dist.join(&name);

        if let Some(expected) = manifest.get(&name) {
            if dest.is_file() && verify_sha512(&dest, expected).is_ok() {
                continue;
            }
        } else if dest.exists() {
            continue;
        }

        if item.url.starts_with("git+") {
            if !dest.exists() {
                clone_git_source(&item.url, &dest)?;
            }
            continue;
        }

        if let Some(path) = item.url.strip_prefix("file://") {
            let src = Path::new(path);
            if !dest.exists() {
                if src.is_dir() {
                    copy_dir(src, &dest)?;
                } else {
                    fs::copy(src, &dest).map_err(|e| {
                        format!(
                            "cannot copy source {} to {}: {}",
                            src.display(),
                            dest.display(),
                            e
                        )
                    })?;
                }
            }
            continue;
        }

        let candidates = source_candidates(&item.url);
        if candidates.is_empty() {
            return Err(format!("unsupported SRC_URI entry: {}", item.url));
        }

        let mut last_error = String::new();
        let mut downloaded = false;
        for url in &candidates {
            if dest.exists() {
                let _ = fs::remove_file(&dest);
            }
            match crate::fetch::download_file(url, &dest.to_string_lossy(), &name) {
                Ok(()) => {
                    if let Some(expected) = manifest.get(&name) {
                        if let Err(e) = verify_sha512(&dest, expected) {
                            last_error = format!("{}: {}", url, e);
                            let _ = fs::remove_file(&dest);
                            continue;
                        }
                    }
                    downloaded = true;
                    break;
                }
                Err(e) => last_error = format!("{}: {}", url, e),
            }
        }
        if !downloaded {
            return Err(format!(
                "cannot fetch {} (tried {}): {}",
                name,
                candidates.len(),
                last_error
            ));
        }
    }

    Ok(())
}

fn clone_git_source(url: &str, dest: &Path) -> Result<(), String> {
    let url = url.trim_start_matches("git+");
    let (url, query) = url.split_once('?').unwrap_or((url, ""));
    let mut branch = None;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("branch=") {
            branch = Some(value.to_string());
        }
    }

    let mut command = Command::new("git");
    command.arg("clone").arg("--depth").arg("1");
    if let Some(branch) = branch {
        command.arg("--branch").arg(branch);
    }
    command.arg(url).arg(dest);
    let status = command
        .status()
        .map_err(|e| format!("cannot run git: {}", e))?;
    if !status.success() {
        return Err(format!("git clone failed: {}", url));
    }
    Ok(())
}

fn copy_dir(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let target = dest.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target)?;
        } else {
            fs::copy(&path, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn source_name(item: &SourceItem) -> String {
    if let Some(rename) = &item.rename {
        return rename.clone();
    }
    let raw = item.url.trim_start_matches("git+");
    let raw = raw.split('?').next().unwrap_or(raw);
    let raw = raw.split('#').next().unwrap_or(raw);
    let base = raw.rsplit('/').next().unwrap_or(raw);
    if base.is_empty() {
        "source".to_string()
    } else {
        base.to_string()
    }
}

/// Candidate URLs for one `SRC_URI` entry, most-specific first.
pub fn source_candidates(url: &str) -> Vec<String> {
    if url.starts_with("http://") || url.starts_with("https://") {
        return vec![url.to_string()];
    }
    if url.starts_with("ftp://") {
        return vec![url.replacen("ftp://", "https://", 1), url.to_string()];
    }
    let Some(rest) = url.strip_prefix("mirror://") else {
        return Vec::new();
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let file = path.rsplit('/').next().unwrap_or(path);
    let mut urls = Vec::new();

    match host {
        "gentoo" => urls.push(format!("https://distfiles.gentoo.org/distfiles/{}", path)),
        "gnu" => {
            urls.push(format!("https://ftp.gnu.org/gnu/{}", path));
            urls.push(format!("https://mirrors.kernel.org/gnu/{}", path));
        }
        "sourceforge" => {
            let (project, _rest) = path.split_once('/').unwrap_or((path, ""));
            urls.push(format!(
                "https://downloads.sourceforge.net/{}/{}",
                project, file
            ));
            urls.push(format!(
                "https://master.dl.sourceforge.net/project/{}/{}",
                project, file
            ));
        }
        "gnome" => urls.push(format!("https://download.gnome.org/sources/{}", path)),
        "kde" => urls.push(format!("https://download.kde.org/stable/{}", path)),
        "freedesktop" => urls.push(format!("https://freedesktop.org/software/{}", path)),
        "xorg" => urls.push(format!("https://www.x.org/releases/{}", path)),
        "apache" => urls.push(format!("https://archive.apache.org/dist/{}", path)),
        "cpan" => urls.push(format!("https://cpan.metacpan.org/authors/id/{}", path)),
        "pypi" => {
            let parts: Vec<&str> = path.split('/').collect();
            if parts.len() >= 3 {
                let first = parts[0];
                let name = parts[1];
                urls.push(format!(
                    "https://files.pythonhosted.org/packages/source/{}/{}/{}",
                    first, name, file
                ));
            }
        }
        "rubygems" => urls.push(format!("https://rubygems.org/downloads/{}", file)),
        "npm" => urls.push(format!("https://registry.npmjs.org/{}/-", path)),
        _ => {}
    }

    // Gentoo mirrors are a useful last resort for every mirror:// scheme.
    urls.push(format!("https://distfiles.gentoo.org/distfiles/{}", file));
    urls.dedup();
    urls
}

fn read_manifest(path: &Path) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(content) = fs::read_to_string(path) else {
        return map;
    };
    for line in content.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("DIST") {
            continue;
        }
        let Some(name) = fields.next() else { continue };
        let mut sha512 = None;
        while let Some(field) = fields.next() {
            if field == "SHA512" {
                sha512 = fields.next().map(|v| v.to_string());
                break;
            }
        }
        if let Some(hash) = sha512 {
            map.insert(name.to_string(), hash);
        }
    }
    map
}

fn verify_sha512(path: &Path, expected: &str) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {}", path.display(), e))?;
    let digest = Sha512::digest(&bytes);
    let actual = format!("{:x}", digest);
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(format!(
            "SHA512 mismatch for {} (expected {}, got {})",
            path.display(),
            expected,
            actual
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn generate_hook(
    phase: &str,
    env_content: &str,
    ebuild_content: &str,
    cit_bin: &str,
    category: &str,
    pn: &str,
    pv: &str,
    pr: &str,
    pvr: &str,
    p: &str,
    pf: &str,
) -> String {
    let template = r#"#!/bin/bash
export CIT_INSTALL_DIR="${CIT_INSTALL_DIR:-/}"
export ROOT="$CIT_INSTALL_DIR"
export EROOT="$ROOT"
export D="$ROOT"
export ED="$D"
export EPREFIX=""
export ECLASSDIR="$ROOT/usr/share/cit/eclass"
export CIT_ECLASSDIR="$ECLASSDIR"
export CIT_BIN="__CIT_BIN__"
export CIT_META="$(mktemp -d)"
export PN="__PN__"
export PV="__PV__"
export PR="__PR__"
export PVR="__PVR__"
export P="__P__"
export PF="__PF__"
export CATEGORY="__CATEGORY__"
export WORKDIR="$ROOT/usr/share/cit/build"
export DISTDIR="$WORKDIR"
export S="$WORKDIR"
export FILESDIR="$ROOT/usr/share/cit/files"
export T="${TMPDIR:-/tmp}"
export ARCH="__ARCH__"
export CHOST="__CHOST__"
export CBUILD="__CHOST__"
mkdir -p "$WORKDIR"
__ENV__
__EBUILD__
if declare -F __PHASE__ >/dev/null; then __PHASE__; fi
"#;
    let chost = format!("{}-pc-linux-gnu", crate::arch::canonical());
    template
        .replace("__CIT_BIN__", cit_bin)
        .replace("__CATEGORY__", category)
        .replace("__PN__", pn)
        .replace("__PV__", pv)
        .replace("__PR__", pr)
        .replace("__PVR__", pvr)
        .replace("__P__", p)
        .replace("__PF__", pf)
        .replace("__ARCH__", crate::arch::canonical())
        .replace("__CHOST__", &chost)
        .replace("__ENV__", env_content)
        .replace("__EBUILD__", ebuild_content)
        .replace("__PHASE__", phase)
}

pub fn ebuild_package_name(ebuild_path: &Path) -> String {
    let stem = ebuild_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("package");
    let dir_name = ebuild_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or(stem);
    split_stem(stem, dir_name).0
}

pub fn split_stem(stem: &str, dir_name: &str) -> (String, String, String) {
    // Peel off a trailing -rN revision first.
    let (base, pr) = match stem.rfind("-r") {
        Some(idx) => {
            let digits = &stem[idx + 2..];
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                (&stem[..idx], stem[idx + 1..].to_string())
            } else {
                (stem, "r0".to_string())
            }
        }
        None => (stem, "r0".to_string()),
    };

    // Normal layout: <category>/<pn>/<pn>-<pv>.ebuild.
    let prefix = format!("{}-", dir_name);
    if let Some(pv) = base.strip_prefix(&prefix) {
        if !pv.is_empty() {
            return (dir_name.to_string(), pv.to_string(), pr);
        }
    }

    // Standalone ebuild: the version starts at the last '-' followed by a
    // digit (`libfoo2-1.0` -> `libfoo2`, `1.0`).
    let bytes = base.as_bytes();
    for i in (1..bytes.len()).rev() {
        if bytes[i] == b'-' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
            return (base[..i].to_string(), base[i + 1..].to_string(), pr);
        }
    }

    (dir_name.to_string(), base.to_string(), pr)
}

fn read_meta(meta: &Path, key: &str) -> String {
    fs::read_to_string(meta.join(key))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for c in input.chars() {
        match c {
            '(' | ')' => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                tokens.push(c.to_string());
            }
            c if c.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_atom_raw(token: &str) -> Vec<String> {
    let mut s = token.trim();
    if s.is_empty() || s == "(" || s == ")" || s == "||" {
        return Vec::new();
    }
    s = s.trim_start_matches(['!', '=', '>', '<', '~']);
    if let Some(idx) = s.find(['[', ':']) {
        s = &s[..idx];
    }
    if s.is_empty() || s.contains('*') || s.starts_with('-') {
        return Vec::new();
    }
    vec![s.to_string()]
}

fn parse_group_raw(tokens: &[String], pos: &mut usize, use_flags: &HashSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    while *pos < tokens.len() {
        let token = tokens[*pos].as_str();
        match token {
            ")" => {
                *pos += 1;
                break;
            }
            "(" => {
                *pos += 1;
                out.extend(parse_group_raw(tokens, pos, use_flags));
            }
            "||" | "^^" | "??" => {
                *pos += 1;
                if tokens.get(*pos).map(|s| s.as_str()) == Some("(") {
                    *pos += 1;
                    let mut alternatives: Vec<Vec<String>> = Vec::new();
                    while *pos < tokens.len() && tokens[*pos] != ")" {
                        if tokens[*pos] == "(" {
                            *pos += 1;
                            alternatives.push(parse_group_raw(tokens, pos, use_flags));
                        } else {
                            alternatives.push(parse_atom_raw(&tokens[*pos]));
                            *pos += 1;
                        }
                    }
                    if tokens.get(*pos).map(|s| s.as_str()) == Some(")") {
                        *pos += 1;
                    }
                    if let Some(first) = alternatives.into_iter().find(|a| !a.is_empty()) {
                        out.extend(first);
                    }
                }
            }
            t if t.ends_with('?') => {
                let raw = &t[..t.len() - 1];
                let (negated, flag) = match raw.strip_prefix('!') {
                    Some(flag) => (true, flag),
                    None => (false, raw),
                };
                *pos += 1;
                let mut inner = Vec::new();
                if tokens.get(*pos).map(|s| s.as_str()) == Some("(") {
                    *pos += 1;
                    inner = parse_group_raw(tokens, pos, use_flags);
                }
                let enabled = use_flags.contains(flag);
                if enabled != negated {
                    out.extend(inner);
                }
            }
            t => {
                *pos += 1;
                out.extend(parse_atom_raw(t));
            }
        }
    }
    out
}

fn parse_gentoo_deps_raw(input: &str, use_flags: &HashSet<String>) -> Vec<String> {
    let tokens = tokenize(input);
    let mut pos = 0;
    let raw = parse_group_raw(&tokens, &mut pos, use_flags);
    let mut seen = HashSet::new();
    let mut deps = Vec::new();
    for dep in raw {
        if seen.insert(dep.clone()) {
            deps.push(dep);
        }
    }
    deps
}

/// Parse `SRC_URI` into concrete entries after USE-condition evaluation.
pub fn parse_src_uri(input: &str, use_flags: &HashSet<String>) -> Vec<SourceItem> {
    let tokens = tokenize(input);
    let mut pos = 0;
    let expanded = src_group(&tokens, &mut pos, use_flags);

    let mut items = Vec::new();
    let mut i = 0;
    while i < expanded.len() {
        if expanded[i] == "->" {
            i += 1;
            continue;
        }
        let url = expanded[i].clone();
        let mut rename = None;
        i += 1;
        if expanded.get(i).map(|s| s.as_str()) == Some("->") {
            rename = expanded.get(i + 1).cloned();
            i += 2;
        }
        if url.contains("://") || url.starts_with("git+") || url.starts_with("file://") {
            items.push(SourceItem { url, rename });
        }
    }
    items
}

fn src_group(tokens: &[String], pos: &mut usize, use_flags: &HashSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    while *pos < tokens.len() {
        let token = tokens[*pos].as_str();
        match token {
            ")" => {
                *pos += 1;
                break;
            }
            "(" => {
                *pos += 1;
                out.extend(src_group(tokens, pos, use_flags));
            }
            "||" | "^^" | "??" => {
                *pos += 1;
                if tokens.get(*pos).map(|s| s.as_str()) == Some("(") {
                    *pos += 1;
                    let mut alternatives: Vec<Vec<String>> = Vec::new();
                    while *pos < tokens.len() && tokens[*pos] != ")" {
                        if tokens[*pos] == "(" {
                            *pos += 1;
                            alternatives.push(src_group(tokens, pos, use_flags));
                        } else {
                            alternatives.push(vec![tokens[*pos].clone()]);
                            *pos += 1;
                        }
                    }
                    if tokens.get(*pos).map(|s| s.as_str()) == Some(")") {
                        *pos += 1;
                    }
                    if let Some(first) = alternatives.into_iter().find(|a| !a.is_empty()) {
                        out.extend(first);
                    }
                }
            }
            t if t.ends_with('?') => {
                let raw = &t[..t.len() - 1];
                let (negated, flag) = match raw.strip_prefix('!') {
                    Some(flag) => (true, flag),
                    None => (false, raw),
                };
                *pos += 1;
                let mut inner = Vec::new();
                if tokens.get(*pos).map(|s| s.as_str()) == Some("(") {
                    *pos += 1;
                    inner = src_group(tokens, pos, use_flags);
                }
                let enabled = use_flags.contains(flag);
                if enabled != negated {
                    out.extend(inner);
                }
            }
            t => {
                *pos += 1;
                out.push(t.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_revisions() {
        assert_eq!(
            split_stem("hello-1.2.3", "hello"),
            ("hello".to_string(), "1.2.3".to_string(), "r0".to_string())
        );
        assert_eq!(
            split_stem("hello-1.2.3-r4", "hello"),
            ("hello".to_string(), "1.2.3".to_string(), "r4".to_string())
        );
        assert_eq!(
            split_stem("libfoo2-1.0", "unrelated"),
            ("libfoo2".to_string(), "1.0".to_string(), "r0".to_string())
        );
        assert_eq!(
            split_stem("gtk+-3.24.0", "gtk+"),
            ("gtk+".to_string(), "3.24.0".to_string(), "r0".to_string())
        );
    }

    #[test]
    fn expands_use_conditionals_in_dependencies() {
        let mut flags = HashSet::new();
        flags.insert("ssl".to_string());
        let deps = parse_gentoo_deps_raw(
            "dev-libs/foo ssl? ( dev-libs/openssl ) !ssl? ( dev-libs/gnutls )",
            &flags,
        );
        assert_eq!(deps, vec!["dev-libs/foo", "dev-libs/openssl"]);
    }

    #[test]
    fn takes_first_or_alternative() {
        let flags = HashSet::new();
        let deps = parse_gentoo_deps_raw("|| ( app-editors/vim app-editors/emacs )", &flags);
        assert_eq!(deps, vec!["app-editors/vim"]);
    }

    #[test]
    fn parses_src_uri_renames_and_conditions() {
        let mut flags = HashSet::new();
        flags.insert("nls".to_string());
        let items = parse_src_uri(
            "https://example.org/a.tar.gz -> renamed.tar.gz nls? ( mirror://gnu/b/c.tar.gz ) !nls? ( https://example.org/skip.tar.gz )",
            &flags,
        );
        assert_eq!(
            items,
            vec![
                SourceItem {
                    url: "https://example.org/a.tar.gz".to_string(),
                    rename: Some("renamed.tar.gz".to_string())
                },
                SourceItem {
                    url: "mirror://gnu/b/c.tar.gz".to_string(),
                    rename: None
                }
            ]
        );
    }

    #[test]
    fn maps_common_mirror_schemes() {
        assert!(source_candidates("mirror://gnu/hello/hello-2.12.3.tar.gz")
            .contains(&"https://ftp.gnu.org/gnu/hello/hello-2.12.3.tar.gz".to_string()));
        assert!(source_candidates("mirror://sourceforge/foo/bar-1.0.tar.gz")
            .contains(&"https://downloads.sourceforge.net/foo/bar-1.0.tar.gz".to_string()));
    }
}
