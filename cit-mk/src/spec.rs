//! Declarative image specifications for `cit-mk iso`.
//!
//! A spec describes an *image* (identity, repos, package selection, boot,
//! users and configuration). It deliberately does not describe how packages
//! are built: that stays in `cit build` / `sinstal`.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn default_schema() -> u32 {
    1
}
fn default_arch() -> String {
    "x86_64".to_string()
}
fn default_format() -> Format {
    Format::Rootfs
}
fn default_repo_kind() -> String {
    "citpkg".to_string()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Rootfs,
    Iso,
}

impl Format {
    pub fn as_str(&self) -> &'static str {
        match self {
            Format::Rootfs => "rootfs",
            Format::Iso => "iso",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageSpec {
    #[serde(default = "default_schema")]
    pub schema: u32,
    pub image: ImageSection,
    #[serde(default)]
    pub base: BaseSection,
    #[serde(default)]
    pub kernel: Option<KernelSection>,
    #[serde(default)]
    pub init: Option<InitSection>,
    #[serde(default)]
    pub repos: BTreeMap<String, RepoSpec>,
    #[serde(default)]
    pub packages: PackagesSection,
    #[serde(default)]
    pub users: UsersSection,
    #[serde(default)]
    pub locale: LocaleSection,
    #[serde(default)]
    pub network: NetworkSection,
    #[serde(default)]
    pub services: ServicesSection,
    #[serde(default)]
    pub verify: VerifySection,
    /// Files copied into the image after packages are staged.
    ///
    /// The key is an absolute destination inside the image and the value is a
    /// path relative to the spec file (or absolute). This is for image-owned
    /// configuration, not for shipping package contents.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageSection {
    pub id: String,
    pub pretty_name: String,
    /// `NAME=` in os-release; defaults to `pretty_name`.
    #[serde(default)]
    pub name: Option<String>,
    pub version: String,
    #[serde(default = "default_arch")]
    pub arch: String,
    #[serde(default = "default_format")]
    pub format: Format,
    /// Output path. A directory for `rootfs`, a file for `iso`.
    pub output: String,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    /// Icon name written as `LOGO=` in `os-release` (for example
    /// `citadelos-logo`). Desktops such as KDE use it in "About this System".
    #[serde(default)]
    pub logo: Option<String>,
    /// Distribution family staged into the image (`artix`, `arch`, `devuan`).
    /// Repositories outside this family are configured for `cit` inside the
    /// image but are not mixed into its rootfs. Defaults to the prefix of the
    /// first non-source repository.
    #[serde(default)]
    pub distro: Option<String>,
    /// Copy the source repositories into `/citadel/core` in the image so the
    /// finished system can install packages offline with `cit`.
    #[serde(default)]
    pub include_repo: bool,
    /// Fixed machine-id (32 hex chars). Generated when omitted.
    #[serde(default)]
    pub machine_id: Option<String>,
}

impl ImageSection {
    pub fn effective_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.pretty_name)
    }

    pub fn hostname(&self) -> &str {
        self.hostname.as_deref().unwrap_or(&self.id)
    }

    pub fn pretty_version(&self) -> String {
        format!("{} {}", self.pretty_name, self.version)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseSection {
    /// `glibc` or `musl`; informational for now.
    #[serde(default)]
    pub libc: Option<String>,
    /// Init system name, e.g. `cinitd`, `runit`.
    #[serde(default)]
    pub init: Option<String>,
    /// Login shell for generated users.
    #[serde(default)]
    pub shell: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelSection {
    /// Kernel image on the host. Takes precedence over `package`.
    #[serde(default)]
    pub path: Option<String>,
    /// Package that provides the kernel; added to the package closure.
    #[serde(default)]
    pub package: Option<String>,
    /// Kernel command line written to the bootloader entry.
    #[serde(default)]
    pub cmdline: Option<String>,
}

impl KernelSection {
    pub fn cmdline(&self) -> &str {
        self.cmdline
            .as_deref()
            .unwrap_or("quiet loglevel=4 console=tty0")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitSection {
    /// Copy this file into the initramfs as `/init`.
    #[serde(default)]
    pub path: Option<String>,
    /// Program the generated `/init` shim should exec. Default `/sbin/init`.
    #[serde(default)]
    pub command: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoSpec {
    /// Local directory, `file://` URL, or the base URL of a native repository.
    pub url: String,
    /// `citpkg`, `arch`, `deb`, `rpm`, `apk`, `xbps` or `source`.
    ///
    /// Native repositories contribute binary packages that `cit-mk iso`
    /// fetches and extracts. `source` marks a source-build collection (AUR,
    /// Gentoo, PKGBUILD, ebuild): it is written to `/etc/cit.conf` for `cit`
    /// inside the image and is not staged.
    #[serde(default = "default_repo_kind", rename = "type")]
    pub kind: String,
    /// For source repositories: `aur`, `gentoo`, `pkgbuild` or `ebuild`.
    #[serde(default)]
    pub source: Option<String>,
    /// Higher wins when two repositories provide the same package.
    #[serde(default)]
    pub priority: i64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Suite for Debian-style repositories.
    #[serde(default)]
    pub suite: Option<String>,
    /// Distribution family hint for native repositories.
    #[serde(default)]
    pub distro: Option<String>,
    /// Version/release hint for native repositories.
    #[serde(default)]
    pub version: Option<String>,
    /// Package names this repository must never supply.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// If non-empty, this repository only supplies matching packages.
    #[serde(default)]
    pub only: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackagesSection {
    #[serde(default)]
    pub base: Vec<String>,
    #[serde(default)]
    pub extra: Vec<String>,
    /// Names that must not end up in the image.
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl PackagesSection {
    pub fn requested(&self) -> impl Iterator<Item = &String> {
        self.base.iter().chain(self.extra.iter())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsersSection {
    /// Name of the default (non-root) user. No user is created when omitted.
    #[serde(default, rename = "default")]
    pub default_user: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub uid: Option<u32>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub home: Option<String>,
    /// Crypt(3) hash for the default user (e.g. from `openssl passwd -6`).
    /// The account is locked when omitted.
    #[serde(default, rename = "password_hash")]
    pub password_hash: Option<String>,
    /// Crypt(3) hash for root. Root is locked when omitted.
    #[serde(default, rename = "root_password_hash")]
    pub root_password_hash: Option<String>,
    /// Plaintext password for the default user; hashed at build time with
    /// `openssl passwd -6`. Takes precedence over `password_hash`.
    #[serde(default)]
    pub password: Option<String>,

    /// Plaintext password for root; hashed at build time. Takes precedence
    /// over `root_password_hash`.
    #[serde(default)]
    pub root_password: Option<String>,
}

impl UsersSection {
    pub fn uid(&self) -> u32 {
        self.uid.unwrap_or(1000)
    }

    pub fn shell(&self, default: &str) -> String {
        self.shell.clone().unwrap_or_else(|| default.to_string())
    }

    pub fn home(&self) -> Option<String> {
        self.default_user.as_ref().map(|user| {
            self.home
                .clone()
                .unwrap_or_else(|| format!("/home/{}", user))
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocaleSection {
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub keymap: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkSection {
    /// Informational; the package selection determines the actual manager.
    #[serde(default)]
    pub manager: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServicesSection {
    /// Services to enable. The exact mechanism depends on the init system.
    #[serde(default)]
    pub enable: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifySection {
    /// Absolute paths that must exist in the finished image.
    #[serde(default)]
    pub required: Vec<String>,
    /// Allow dangling symlinks (off by default).
    #[serde(default)]
    pub allow_broken_symlinks: bool,
}

impl ImageSpec {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("read image spec {}", path.display()))?;
        let spec: ImageSpec = toml::from_str(&text)
            .with_context(|| format!("parse image spec {}", path.display()))?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema != 1 {
            bail!(
                "unsupported spec schema {} (only schema = 1 is supported)",
                self.schema
            );
        }
        if self.image.id.trim().is_empty() {
            bail!("[image] id must not be empty");
        }
        if !self
            .image
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!(
                "[image] id '{}' may only contain letters, digits, '-' and '_'",
                self.image.id
            );
        }
        if self.image.version.trim().is_empty() {
            bail!("[image] version must not be empty");
        }
        if self.image.output.trim().is_empty() {
            bail!("[image] output must not be empty");
        }
        if let Some(id) = &self.image.machine_id {
            if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
                bail!("[image] machine_id must be exactly 32 hex characters");
            }
        }
        if !self.packages.requested().next().is_some()
            && self
                .kernel
                .as_ref()
                .and_then(|k| k.package.as_ref())
                .is_none()
        {
            bail!("[packages] selects no packages and no kernel package is set");
        }
        for (name, repo) in &self.repos {
            let source_ok = repo.kind != "source"
                || matches!(
                    repo.source.as_deref(),
                    Some("aur") | Some("gentoo") | Some("pkgbuild") | Some("ebuild")
                );
            if !matches!(
                repo.kind.as_str(),
                "citpkg" | "arch" | "deb" | "rpm" | "apk" | "xbps" | "source"
            ) || !source_ok
            {
                bail!(
                    "repository '{}' uses unsupported type '{}' \
                     (expected citpkg, arch, deb, rpm, apk, xbps, or source with \
                     source = \"aur\"|\"gentoo\"|\"pkgbuild\"|\"ebuild\")",
                    name,
                    repo.kind
                );
            }
            if repo.url.trim().is_empty() {
                bail!("repository '{}' has an empty url", name);
            }
            let local_source = repo.kind == "source"
                && repo.source.as_deref() == Some("gentoo")
                && (repo.url.trim().is_empty() || repo.url.starts_with('/'));
            if repo.kind != "citpkg"
                && !local_source
                && !repo.url.starts_with("http://")
                && !repo.url.starts_with("https://")
            {
                bail!(
                    "repository '{}' is type '{}' but the url is not http(s): {}",
                    name,
                    repo.kind,
                    repo.url
                );
            }
        }
        if self.image.include_repo && self.repos.values().any(|repo| repo.kind != "citpkg") {
            bail!("[image] include_repo is only supported for citpkg repositories");
        }
        for destination in self.files.keys() {
            if !destination.starts_with('/') {
                bail!(
                    "[files] destination '{}' must be an absolute path inside the image",
                    destination
                );
            }
            if destination
                .split('/')
                .any(|part| part == ".." || part == ".")
            {
                bail!(
                    "[files] destination '{}' must not contain '.' or '..' components",
                    destination
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
schema = 1

[image]
id = "citadel"
pretty_name = "CitadelOS"
version = "0.2.0"
output = "out"

[repos]
core = { url = "/tmp/core" }

[packages]
base = ["bash"]
"#;

    fn parse(text: &str) -> ImageSpec {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn parses_a_minimal_spec_and_defaults() {
        let spec = parse(MINIMAL);
        assert_eq!(spec.image.format, Format::Rootfs);
        assert_eq!(spec.image.effective_name(), "CitadelOS");
        assert_eq!(spec.image.hostname(), "citadel");
        assert!(spec.repos["core"].enabled);
        spec.validate().unwrap();
    }

    #[test]
    fn rejects_unknown_fields() {
        let text = MINIMAL.replace("output = \"out\"", "output = \"out\"\nmystery = 1");
        assert!(toml::from_str::<ImageSpec>(&text).is_err());
    }

    #[test]
    fn rejects_unsupported_repo_types() {
        let text = MINIMAL.replace(
            "url = \"/tmp/core\"",
            "url = \"/tmp/core\", type = \"pacman\"",
        );
        let spec = parse(&text);
        let error = spec.validate().unwrap_err().to_string();
        assert!(error.contains("unsupported type"));
    }

    #[test]
    fn accepts_native_arch_repositories_and_image_files() {
        let text = format!(
            "{}\n[repos.native]\nurl = \"https://example.invalid/artix/system/os/x86_64\"\n\
             type = \"arch\"\n\n[files]\n\"/etc/fastfetch/config.jsonc\" = \"branding/fastfetch.jsonc\"\n",
            MINIMAL.replace("[repos]\ncore = { url = \"/tmp/core\" }", "")
        );
        let spec = parse(&text);
        spec.validate().unwrap();
        assert!(spec.files.contains_key("/etc/fastfetch/config.jsonc"));
    }

    #[test]
    fn rejects_relative_image_file_destinations() {
        let text = format!("{}\n[files]\n\"etc/motd\" = \"motd\"\n", MINIMAL);
        let spec = parse(&text);
        assert!(spec
            .validate()
            .unwrap_err()
            .to_string()
            .contains("absolute path"));
    }

    #[test]
    fn rejects_bad_schema_and_machine_id() {
        let spec = parse(&MINIMAL.replace("schema = 1", "schema = 9"));
        assert!(spec.validate().unwrap_err().to_string().contains("schema"));

        let spec =
            parse(&MINIMAL.replace("output = \"out\"", "output = \"out\"\nmachine_id = \"abc\""));
        assert!(spec
            .validate()
            .unwrap_err()
            .to_string()
            .contains("machine_id"));
    }

    #[test]
    fn users_honour_an_explicit_home() {
        let spec = parse(&format!(
            "{}\n[users]\ndefault = \"cit\"\nhome = \"/srv/cit\"\n",
            MINIMAL
        ));
        assert_eq!(spec.users.home().as_deref(), Some("/srv/cit"));
        assert_eq!(spec.users.uid(), 1000);
    }
}
