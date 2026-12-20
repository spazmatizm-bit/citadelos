//! Versioned install spec for citstrap v2.
//!
//! `schema = 2` is the native format. The legacy image spec used by
//! `examples/rootfs.toml` is still understood so existing profiles keep
//! working; a v2 file simply has more control over storage and boot.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::model::{
    BootConfig, Bootloader, Encryption, Firmware, InstallConfig, PackagesConfig, Profile, RepoSpec,
    RootFs, StorageConfig, Swap, SystemIdentity,
};

#[derive(Debug, Default, Deserialize)]
struct SpecFile {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    profile: Option<Profile>,
    #[serde(default)]
    storage: StorageConfig,
    #[serde(default)]
    boot: BootConfig,
    #[serde(default)]
    system: SystemIdentity,
    #[serde(default)]
    packages: PackagesConfig,
    #[serde(default)]
    services: ServicesSection,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    repos: BTreeMap<String, RepoSpec>,
    #[serde(default)]
    mirrors: Vec<String>,
    #[serde(default)]
    offline: bool,

    // Legacy image-spec sections. They are read only when the matching v2
    // section is absent.
    #[serde(default)]
    image: Option<LegacyImage>,
    #[serde(default)]
    base: Option<LegacyBase>,
    #[serde(default)]
    kernel: Option<LegacyKernel>,
    #[serde(default)]
    users: Option<LegacyUsers>,
    #[serde(default)]
    locale: Option<LegacyLocale>,
    #[serde(default)]
    network: Option<LegacyNetwork>,
}

#[derive(Debug, Default, Deserialize)]
struct ServicesSection {
    #[serde(default)]
    enable: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyImage {
    #[serde(default)]
    hostname: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyBase {
    #[serde(default)]
    init: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyKernel {
    #[serde(default)]
    package: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyUsers {
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    root_password: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyLocale {
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    keymap: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyNetwork {
    #[serde(default)]
    manager: Option<String>,
}

impl SpecFile {
    fn into_config(self, target: PathBuf, cache: PathBuf) -> InstallConfig {
        let mut config = InstallConfig {
            target,
            cache,
            ..InstallConfig::default()
        };

        config.storage = self.storage;
        config.boot = self.boot;
        config.system = self.system;
        config.packages = self.packages;
        config.files = self.files;
        config.repos = self.repos;
        config.mirrors = self.mirrors;
        config.offline = self.offline;
        config.services = self.services.enable;

        if let Some(profile) = self.profile {
            config.profile = profile;
        }

        // Legacy image spec compatibility.
        if let Some(image) = self.image {
            if let Some(hostname) = image.hostname {
                config.system.hostname = hostname;
            }
        }
        if let Some(base) = self.base {
            if let Some(init) = base.init {
                config.system.init = init;
            }
        }
        if let Some(kernel) = self.kernel {
            if let Some(package) = kernel.package {
                config.system.kernel = package;
            }
        }
        if let Some(users) = self.users {
            if let Some(default) = users.default {
                config.system.username = default;
            }
            if let Some(password) = users.password {
                config.system.user_password = password;
            }
            if let Some(password) = users.root_password {
                config.system.root_password = password;
            }
        }
        if let Some(locale) = self.locale {
            if let Some(timezone) = locale.timezone {
                config.system.timezone = timezone;
            }
            if let Some(keymap) = locale.keymap {
                config.system.keymap = keymap;
            }
            if let Some(language) = locale.language {
                config.system.locale = language;
            }
        }
        if let Some(network) = self.network {
            if let Some(manager) = network.manager {
                if !config.services.iter().any(|s| s == &manager) {
                    config.services.push(manager);
                }
            }
        }

        if config.repos.is_empty() {
            config.repos = default_repos();
        }
        config
    }
}

/// Every public repository CitadelOS knows about. `--repos` can name any of
/// them even on a host without `/etc/cit.conf`.
pub fn known_repos() -> BTreeMap<String, RepoSpec> {
    let mut repos = BTreeMap::new();
    let mut add = |name: &str,
                   url: &str,
                   kind: &str,
                   priority: i32,
                   distro: Option<&str>,
                   version: Option<&str>| {
        repos.insert(
            name.to_string(),
            RepoSpec {
                url: url.to_string(),
                kind: kind.to_string(),
                enabled: true,
                priority,
                suite: None,
                distro: distro.map(str::to_string),
                version: version.map(str::to_string),
            },
        );
    };
    add(
        "cachyos/cachyos",
        "https://mirror.cachyos.org/repo/x86_64/cachyos",
        "arch",
        30,
        Some("cachyos"),
        None,
    );
    add(
        "arch/core",
        "https://geo.mirror.pkgbuild.com/core/os/x86_64",
        "arch",
        20,
        Some("arch"),
        None,
    );
    add(
        "arch/extra",
        "https://geo.mirror.pkgbuild.com/extra/os/x86_64",
        "arch",
        15,
        Some("arch"),
        None,
    );
    add(
        "arch/multilib",
        "https://geo.mirror.pkgbuild.com/multilib/os/x86_64",
        "arch",
        15,
        Some("arch"),
        None,
    );
    add(
        "fedora/43",
        "https://mirrors.kernel.org/fedora/releases/43/Everything/x86_64/os",
        "rpm",
        10,
        Some("fedora"),
        Some("43"),
    );
    add(
        "rpmfusion/free",
        "https://download1.rpmfusion.org/free/fedora/releases/43/Everything/x86_64/os",
        "rpm",
        10,
        Some("rpmfusion"),
        Some("43"),
    );
    add(
        "rpmfusion/nonfree",
        "https://download1.rpmfusion.org/nonfree/fedora/releases/43/Everything/x86_64/os",
        "rpm",
        10,
        Some("rpmfusion"),
        Some("43"),
    );
    add(
        "source/aur",
        "https://aur.archlinux.org",
        "aur",
        0,
        None,
        None,
    );
    add(
        "source/gentoo",
        "https://gitweb.gentoo.org/repo/gentoo.git",
        "gentoo",
        0,
        None,
        None,
    );
    drop(add);
    repos
}

/// Repositories used when a spec or the CLI does not supply any. Arch Linux
/// is the base and CachyOS provides the optimised kernel and userspace; the
/// other distributions are configured for `cit` but not staged by citstrap.
pub fn default_repos() -> BTreeMap<String, RepoSpec> {
    known_repos()
        .into_iter()
        .filter(|(name, _)| name.starts_with("arch/") || name.starts_with("cachyos/"))
        .collect()
}

impl InstallConfig {
    pub fn from_spec_file(path: &Path, target: PathBuf, cache: PathBuf) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read spec file {}: {}", path.display(), e))?;
        let spec: SpecFile = toml::from_str(&content)
            .map_err(|e| format!("failed to parse spec file {}: {}", path.display(), e))?;
        if spec.schema > 2 {
            return Err(format!(
                "spec {} uses schema {}; this citstrap understands schema 2 and older",
                path.display(),
                spec.schema
            ));
        }
        Ok(spec.into_config(target, cache))
    }

    /// Parse an inline spec string, used by the TUI review screen and tests.
    pub fn from_spec_str(content: &str, target: PathBuf, cache: PathBuf) -> Result<Self, String> {
        let spec: SpecFile = toml::from_str(content).map_err(|e| format!("invalid spec: {e}"))?;
        Ok(spec.into_config(target, cache))
    }
}

/// CLI-oriented overrides applied after a spec is loaded.
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub disk: Option<String>,
    pub firmware: Option<Firmware>,
    pub root_fs: Option<RootFs>,
    pub encryption: Option<Encryption>,
    pub lvm: Option<bool>,
    pub btrfs_subvolumes: Option<bool>,
    pub swap: Option<Swap>,
    pub bootloader: Option<Bootloader>,
    pub secure_boot: Option<bool>,
    pub hostname: Option<String>,
    pub username: Option<String>,
    pub root_password: Option<String>,
    pub user_password: Option<String>,
    pub timezone: Option<String>,
    pub locale: Option<String>,
    pub keymap: Option<String>,
    pub init: Option<String>,
    pub kernel: Option<String>,
    pub profile: Option<Profile>,
    pub packages: Option<Vec<String>>,
    pub services: Option<Vec<String>>,
    pub mirrors: Option<Vec<String>>,
    pub offline: Option<bool>,
    pub dualboot: Option<bool>,
    pub esp_partition: Option<String>,
    pub reuse_root_partition: Option<String>,
    pub root_size_mib: Option<u64>,
}

impl Overrides {
    pub fn apply(self, config: &mut InstallConfig) {
        if let Some(disk) = self.disk {
            config.storage.disk = disk;
        }
        if let Some(firmware) = self.firmware {
            config.storage.firmware = firmware;
        }
        if let Some(root_fs) = self.root_fs {
            config.storage.root_fs = root_fs;
        }
        if let Some(encryption) = self.encryption {
            config.storage.encryption = encryption;
        }
        if let Some(lvm) = self.lvm {
            config.storage.lvm = lvm;
        }
        if let Some(subvolumes) = self.btrfs_subvolumes {
            config.storage.btrfs_subvolumes = subvolumes;
        }
        if let Some(swap) = self.swap {
            config.storage.swap = swap;
        }
        if let Some(bootloader) = self.bootloader {
            config.boot.bootloader = bootloader;
        }
        if let Some(secure_boot) = self.secure_boot {
            config.boot.secure_boot = secure_boot;
        }
        if let Some(hostname) = self.hostname {
            config.system.hostname = hostname;
        }
        if let Some(username) = self.username {
            config.system.username = username;
        }
        if let Some(password) = self.root_password {
            config.system.root_password = password;
        }
        if let Some(password) = self.user_password {
            config.system.user_password = password;
        }
        if let Some(timezone) = self.timezone {
            config.system.timezone = timezone;
        }
        if let Some(locale) = self.locale {
            config.system.locale = locale;
        }
        if let Some(keymap) = self.keymap {
            config.system.keymap = keymap;
        }
        if let Some(init) = self.init {
            config.system.init = init;
        }
        if let Some(kernel) = self.kernel {
            config.system.kernel = kernel;
        }
        if let Some(profile) = self.profile {
            config.profile = profile;
        }
        if let Some(packages) = self.packages {
            // `--package` is additive: keep the profile/spec package set and
            // append the explicitly requested names.
            let mut base = if config.packages.base.is_empty() {
                config.profile.packages()
            } else {
                config.packages.base.clone()
            };
            base.extend(packages);
            config.packages.base = base;
            config.profile = Profile::Custom;
        }
        if let Some(services) = self.services {
            for service in services {
                if !config.services.contains(&service) {
                    config.services.push(service);
                }
            }
        }
        if let Some(mirrors) = self.mirrors {
            for mirror in mirrors {
                if !config.mirrors.contains(&mirror) {
                    config.mirrors.push(mirror);
                }
            }
        }
        if let Some(offline) = self.offline {
            config.offline = offline;
        }
        if let Some(dualboot) = self.dualboot {
            config.storage.dualboot = dualboot;
        }
        if let Some(partition) = self.esp_partition {
            config.storage.esp_partition = Some(partition);
        }
        if let Some(partition) = self.reuse_root_partition {
            config.storage.reuse_root_partition = Some(partition);
        }
        if let Some(size) = self.root_size_mib {
            config.storage.root_size_mib = Some(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_spec_round_trips_a_complete_plan() {
        let spec = r#"
schema = 2
profile = "desktop"

[storage]
disk = "/dev/vda"
firmware = "uefi"
root_fs = "btrfs"
btrfs_subvolumes = true
lvm = true
swap = { kind = "file", size_mib = 2048 }
encryption = { type = "luks2" }

[boot]
bootloader = "grub"
secure_boot = false

[system]
hostname = "citadel"
username = "citadel"
root_password = "secret"
user_password = "secret"

[services]
enable = ["NetworkManager", "sddm"]

[repos]
"arch/core" = { url = "https://example.invalid/core", type = "arch", priority = 20 }
"#;
        let config =
            InstallConfig::from_spec_str(spec, PathBuf::from("/mnt"), PathBuf::from("/tmp/cache"))
                .unwrap();
        assert_eq!(config.storage.disk, "/dev/vda");
        assert_eq!(config.storage.root_fs, RootFs::Btrfs);
        assert!(config.storage.btrfs_subvolumes);
        assert!(config.storage.lvm);
        assert!(config.storage.encryption.enabled());
        assert_eq!(config.system.hostname, "citadel");
        assert_eq!(config.services, ["NetworkManager", "sddm"]);
        assert!(config.repos.contains_key("arch/core"));
    }

    #[test]
    fn legacy_spec_sections_are_understood() {
        let spec = r#"
schema = 1
[image]
hostname = "legacy"
[base]
init = "systemd"
[kernel]
package = "linux-lts"
[users]
default = "alice"
password = "pw"
root_password = "rootpw"
[locale]
timezone = "Europe/Berlin"
keymap = "de"
language = "de_DE.UTF-8"
[packages]
base = ["base", "systemd"]
[repos]
"arch/core" = { url = "https://example.invalid/core", type = "arch" }
"#;
        let config =
            InstallConfig::from_spec_str(spec, PathBuf::from("/mnt"), PathBuf::from("/tmp/cache"))
                .unwrap();
        assert_eq!(config.system.hostname, "legacy");
        assert_eq!(config.system.kernel, "linux-lts");
        assert_eq!(config.system.username, "alice");
        assert_eq!(config.system.timezone, "Europe/Berlin");
        assert_eq!(config.packages.base, ["base", "systemd"]);
    }

    #[test]
    fn specs_default_to_the_arch_and_cachyos_repositories() {
        let config = InstallConfig::from_spec_str(
            "schema = 2\n[storage]\ndisk = \"/dev/vda\"\n",
            PathBuf::from("/mnt"),
            PathBuf::from("/tmp/cache"),
        )
        .unwrap();
        assert!(config.repos.contains_key("arch/core"));
        assert!(config.repos.contains_key("arch/extra"));
        assert!(config.repos.contains_key("cachyos/cachyos"));
        assert!(!config.repos.keys().any(|name| name.starts_with("artix/")));
    }
}
