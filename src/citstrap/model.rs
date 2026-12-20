//! Install model for citstrap v2.
//!
//! A spec or the TUI produces an [`InstallConfig`]. Everything destructive is
//! derived from that one validated value, so a dry run, an unattended install
//! and the interactive wizard all exercise the same plan.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Firmware {
    Bios,
    #[default]
    Uefi,
}

impl Firmware {
    pub fn as_str(self) -> &'static str {
        match self {
            Firmware::Bios => "BIOS",
            Firmware::Uefi => "UEFI",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RootFs {
    #[default]
    Ext4,
    Btrfs,
    Xfs,
}

impl RootFs {
    pub fn as_str(self) -> &'static str {
        match self {
            RootFs::Ext4 => "ext4",
            RootFs::Btrfs => "btrfs",
            RootFs::Xfs => "xfs",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "ext4" => Ok(RootFs::Ext4),
            "btrfs" => Ok(RootFs::Btrfs),
            "xfs" => Ok(RootFs::Xfs),
            other => Err(format!(
                "unsupported root filesystem '{other}' (use ext4, btrfs or xfs)"
            )),
        }
    }

    pub fn mkfs_tool(self) -> &'static str {
        match self {
            RootFs::Ext4 => "mkfs.ext4",
            RootFs::Btrfs => "mkfs.btrfs",
            RootFs::Xfs => "mkfs.xfs",
        }
    }

    pub fn supports_subvolumes(self) -> bool {
        self == RootFs::Btrfs
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "type")]
pub enum Encryption {
    #[default]
    None,
    #[serde(rename = "luks2")]
    Luks2 {
        /// Optional keyfile. Without one, the passphrase is read from stdin.
        #[serde(default)]
        key_file: Option<PathBuf>,
    },
}

impl Encryption {
    pub fn enabled(&self) -> bool {
        !matches!(self, Encryption::None)
    }

    pub fn key_file(&self) -> Option<&Path> {
        match self {
            Encryption::Luks2 { key_file } => key_file.as_deref(),
            Encryption::None => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind")]
pub enum Swap {
    #[default]
    None,
    Partition {
        #[serde(default = "default_swap_mib")]
        size_mib: u64,
    },
    File {
        #[serde(default = "default_swap_mib")]
        size_mib: u64,
    },
    Zram {
        #[serde(default = "default_zram_mib")]
        size_mib: u64,
    },
}

fn default_swap_mib() -> u64 {
    4096
}

fn default_zram_mib() -> u64 {
    2048
}

impl Swap {
    pub fn needs_partition(&self) -> bool {
        matches!(self, Swap::Partition { .. })
    }

    pub fn size_mib(&self) -> u64 {
        match self {
            Swap::None => 0,
            Swap::Partition { size_mib } | Swap::File { size_mib } | Swap::Zram { size_mib } => {
                *size_mib
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    pub disk: String,
    #[serde(default)]
    pub firmware: Firmware,
    #[serde(default)]
    pub root_fs: RootFs,
    #[serde(default)]
    pub encryption: Encryption,
    #[serde(default)]
    pub lvm: bool,
    #[serde(default)]
    pub btrfs_subvolumes: bool,
    #[serde(default)]
    pub swap: Swap,
    #[serde(default = "default_esp_mib")]
    pub esp_size_mib: u64,
    #[serde(default = "default_bios_boot_mib")]
    pub bios_boot_size_mib: u64,
    #[serde(default)]
    pub mount_options: Vec<String>,
    #[serde(default)]
    pub allow_removable: bool,
    /// Install alongside an existing OS instead of wiping the whole disk.
    #[serde(default)]
    pub dualboot: bool,
    /// Existing ESP to reuse in dual-boot mode (auto-detected when omitted).
    #[serde(default)]
    pub esp_partition: Option<String>,
    /// Existing partition to format as the dual-boot root (free space is used when omitted).
    #[serde(default)]
    pub reuse_root_partition: Option<String>,
    /// Size in MiB for a new dual-boot root partition (all available space when omitted).
    #[serde(default)]
    pub root_size_mib: Option<u64>,
}

fn default_esp_mib() -> u64 {
    512
}

fn default_bios_boot_mib() -> u64 {
    1
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            disk: String::new(),
            firmware: Firmware::Uefi,
            root_fs: RootFs::Ext4,
            encryption: Encryption::None,
            lvm: false,
            btrfs_subvolumes: false,
            swap: Swap::None,
            esp_size_mib: default_esp_mib(),
            bios_boot_size_mib: default_bios_boot_mib(),
            mount_options: Vec::new(),
            allow_removable: false,
            dualboot: false,
            esp_partition: None,
            reuse_root_partition: None,
            root_size_mib: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Bootloader {
    #[default]
    Grub,
    SystemdBoot,
    Refind,
}

impl Bootloader {
    pub fn as_str(self) -> &'static str {
        match self {
            Bootloader::Grub => "grub",
            Bootloader::SystemdBoot => "systemd-boot",
            Bootloader::Refind => "refind",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BootConfig {
    #[serde(default)]
    pub bootloader: Bootloader,
    #[serde(default)]
    pub secure_boot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemIdentity {
    #[serde(default = "default_hostname")]
    pub hostname: String,
    #[serde(default = "default_username")]
    pub username: String,
    #[serde(default = "default_password")]
    pub root_password: String,
    #[serde(default = "default_password")]
    pub user_password: String,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default = "default_locale")]
    pub locale: String,
    #[serde(default = "default_keymap")]
    pub keymap: String,
    #[serde(default = "default_init")]
    pub init: String,
    #[serde(default = "default_kernel")]
    pub kernel: String,
}

fn default_hostname() -> String {
    "citadel".to_string()
}
fn default_username() -> String {
    "citadel".to_string()
}
fn default_password() -> String {
    "0000".to_string()
}
fn default_timezone() -> String {
    "UTC".to_string()
}
fn default_locale() -> String {
    "en_US.UTF-8".to_string()
}
fn default_keymap() -> String {
    "us".to_string()
}
fn default_init() -> String {
    "systemd".to_string()
}
fn default_kernel() -> String {
    "linux-cachyos".to_string()
}

impl Default for SystemIdentity {
    fn default() -> Self {
        Self {
            hostname: default_hostname(),
            username: default_username(),
            root_password: default_password(),
            user_password: default_password(),
            timezone: default_timezone(),
            locale: default_locale(),
            keymap: default_keymap(),
            init: default_init(),
            kernel: default_kernel(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackagesConfig {
    #[serde(default)]
    pub base: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoSpec {
    pub url: String,
    #[serde(default = "default_repo_kind", rename = "type")]
    pub kind: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub suite: Option<String>,
    #[serde(default)]
    pub distro: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

fn default_repo_kind() -> String {
    "arch".to_string()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    Minimal,
    Desktop,
    Custom,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Minimal => "minimal",
            Profile::Desktop => "desktop",
            Profile::Custom => "custom",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "minimal" | "base" => Ok(Profile::Minimal),
            "desktop" | "plasma" | "lxqt" => Ok(Profile::Desktop),
            "custom" => Ok(Profile::Custom),
            other => Err(format!(
                "unknown profile '{other}' (use minimal, desktop or custom)"
            )),
        }
    }

    /// Packages installed on top of the universal base for this profile.
    pub fn packages(self) -> Vec<String> {
        let base = vec![
            "base",
            "systemd",
            "systemd-sysvcompat",
            "dbus",
            "networkmanager",
            "linux-cachyos",
            "linux-firmware",
            "bash",
            "util-linux",
            "iproute2",
            "sudo",
            "nano",
            "vim",
            "fastfetch",
            "pciutils",
            "usbutils",
            "lsof",
            "psmisc",
            "less",
            "file",
            "wget",
            "curl",
            "ntfs-3g",
            "dos2unix",
            "dosfstools",
            "e2fsprogs",
            "btrfs-progs",
            "xfsprogs",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();

        match self {
            Profile::Minimal => base,
            Profile::Desktop => {
                let mut packages = base;
                packages.extend(
                    [
                        // Session, display and audio
                        "plasma-meta",
                        "breeze-icons",
                        "papirus-icon-theme",
                        "xorg-server",
                        "xorg-xinit",
                        "mesa",
                        "xdg-user-dirs",
                        "pipewire",
                        "pipewire-pulse",
                        "wireplumber",
                        "alsa-utils",
                        "dracut",
                        // CLI quality of life
                        "git",
                        "btop",
                        "tmux",
                        "ripgrep",
                        "fd",
                        "fzf",
                        "zsh",
                        "unzip",
                        "7zip",
                        // Desktop applications
                        "firefox",
                        "konsole",
                        "dolphin",
                        "kate",
                        "qalculate-qt",
                        "mpv",
                        "gwenview",
                        "ark",
                        "gparted",
                        // Fonts
                        "ttf-jetbrains-mono",
                        "ttf-firacode-nerd",
                        "noto-fonts",
                        "noto-fonts-emoji",
                    ]
                    .into_iter()
                    .map(str::to_string),
                );
                packages
            }
            Profile::Custom => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallConfig {
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub boot: BootConfig,
    #[serde(default)]
    pub system: SystemIdentity,
    #[serde(default)]
    pub packages: PackagesConfig,
    #[serde(default)]
    pub profile: Profile,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub repos: BTreeMap<String, RepoSpec>,
    #[serde(skip)]
    pub target: PathBuf,
    #[serde(skip)]
    pub cache: PathBuf,
    #[serde(default)]
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub offline: bool,
    #[serde(default)]
    pub resume: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub assume_yes: bool,
}

impl Default for InstallConfig {
    fn default() -> Self {
        Self {
            storage: StorageConfig::default(),
            boot: BootConfig::default(),
            system: SystemIdentity::default(),
            packages: PackagesConfig::default(),
            profile: Profile::Minimal,
            services: Vec::new(),
            files: BTreeMap::new(),
            repos: BTreeMap::new(),
            target: PathBuf::from("/mnt"),
            cache: PathBuf::from("/var/cache/citstrap"),
            mirrors: Vec::new(),
            offline: false,
            resume: false,
            dry_run: false,
            assume_yes: false,
        }
    }
}

impl InstallConfig {
    /// The explicit package roots for this plan: profile plus any custom list.
    pub fn package_roots(&self) -> Vec<String> {
        let mut roots = if self.packages.base.is_empty() {
            self.profile.packages()
        } else {
            self.packages.base.clone()
        };
        roots.push(self.system.kernel.clone());
        let mut seen = std::collections::HashSet::new();
        roots.retain(|package| seen.insert(package.clone()));
        roots
    }

    pub fn validate(&self) -> Result<(), String> {
        let disk = Path::new(&self.storage.disk);
        if !self.storage.disk.is_empty() && !disk.is_absolute() {
            return Err(format!(
                "disk path must be absolute (got '{}')",
                self.storage.disk
            ));
        }
        if !self.target.is_absolute() {
            return Err(format!(
                "target must be an absolute path (got '{}')",
                self.target.display()
            ));
        }
        if self.storage.btrfs_subvolumes && !self.storage.root_fs.supports_subvolumes() {
            return Err("btrfs subvolumes require --fs btrfs".to_string());
        }
        if self.storage.dualboot {
            if self.boot.bootloader != Bootloader::Grub {
                return Err(
                    "dual-boot installs currently require the grub bootloader (--bootloader grub)"
                        .to_string(),
                );
            }
            if self.storage.encryption.enabled() {
                return Err(
                    "dual-boot installs do not support LUKS2 encryption yet; disable --encrypt"
                        .to_string(),
                );
            }
            if self.storage.lvm {
                return Err("dual-boot installs do not support LVM yet; disable --lvm".to_string());
            }
            if self.boot.secure_boot {
                return Err(
                    "dual-boot installs do not enroll Secure Boot keys; existing keys are preserved, so omit --secure-boot"
                        .to_string(),
                );
            }
            if let Some(size) = self.storage.root_size_mib {
                if size < 8192 {
                    return Err(format!(
                        "dual-boot root partition must be at least 8192 MiB (got {size} MiB)"
                    ));
                }
            }
            if let Some(partition) = &self.storage.esp_partition {
                if !Path::new(partition).is_absolute() {
                    return Err(format!(
                        "ESP partition must be an absolute device path (got '{partition}')"
                    ));
                }
                if self.storage.firmware != Firmware::Uefi {
                    return Err("--esp requires UEFI firmware".to_string());
                }
            }
            if let Some(partition) = &self.storage.reuse_root_partition {
                if !Path::new(partition).is_absolute() {
                    return Err(format!(
                        "root partition must be an absolute device path (got '{partition}')"
                    ));
                }
            }
        }
        if self.boot.secure_boot && self.storage.firmware == Firmware::Bios {
            return Err("secure boot requires UEFI firmware".to_string());
        }
        if let Some(key) = self.storage.encryption.key_file() {
            if !key.is_file() {
                return Err(format!("encryption key file not found: {}", key.display()));
            }
        }
        if self
            .packages
            .exclude
            .iter()
            .any(|p| p == &self.system.kernel)
        {
            return Err(format!(
                "the kernel '{}' is excluded but the system needs it",
                self.system.kernel
            ));
        }
        if self.system.init == "cinitd" {
            return Err(
                "cinitd is not a supported CitadelOS init; use systemd (or openrc, runit, s6, dinit)"
                    .to_string(),
            );
        }
        validate_username(&self.system.username)?;
        validate_hostname(&self.system.hostname)?;
        if self.assume_yes && self.system.root_password.is_empty() {
            return Err("--yes requires a root password".to_string());
        }
        if self.assume_yes && self.system.user_password.is_empty() {
            return Err("--yes requires a user password".to_string());
        }
        if !self.assume_yes && !self.dry_run && self.system.root_password.is_empty() {
            return Err("root password must not be empty".to_string());
        }
        Ok(())
    }
}

pub fn validate_username(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("username must not be empty".to_string());
    };
    if !first.is_ascii_lowercase() && first != '_' {
        return Err(format!(
            "invalid username '{name}': must start with a lowercase letter or underscore"
        ));
    }
    if name.len() > 32 {
        return Err("username must be at most 32 characters".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(format!(
            "invalid username '{name}': use lowercase letters, digits, '_' or '-'"
        ));
    }
    Ok(())
}

pub fn validate_hostname(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 63 {
        return Err("hostname must be between 1 and 63 characters".to_string());
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err("hostname must not start or end with '-'".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return Err(format!("invalid hostname '{name}'"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_non_empty_and_include_the_kernel_packages() {
        for profile in [Profile::Minimal, Profile::Desktop] {
            let packages = profile.packages();
            assert!(packages.iter().any(|p| p == "base"));
            assert!(packages.iter().any(|p| p == "linux-cachyos"));
            if profile == Profile::Desktop {
                assert!(packages.iter().any(|p| p == "plasma-meta"));
                assert!(packages.iter().any(|p| p == "dolphin"));
            }
        }
    }

    #[test]
    fn custom_profile_needs_an_explicit_list() {
        assert!(Profile::Custom.packages().is_empty());
    }

    #[test]
    fn validation_rejects_unsafe_identifiers_and_bad_combinations() {
        assert!(validate_username("citadel").is_ok());
        assert!(validate_username("root").is_ok());
        assert!(validate_username("Root").is_err());
        assert!(validate_username("bad name").is_err());
        assert!(validate_hostname("citadel").is_ok());
        assert!(validate_hostname("-bad").is_err());

        let mut config = InstallConfig::default();
        config.storage.disk = "relative".to_string();
        assert!(config.validate().is_err());

        let mut config = InstallConfig::default();
        config.storage.disk = "/dev/null".to_string();
        config.storage.root_fs = RootFs::Ext4;
        config.storage.btrfs_subvolumes = true;
        assert!(config.validate().is_err());

        let mut config = InstallConfig::default();
        config.storage.dualboot = true;
        config.boot.bootloader = Bootloader::SystemdBoot;
        assert!(config.validate().is_err());
        config.boot.bootloader = Bootloader::Grub;
        assert!(config.validate().is_ok());
        config.boot.secure_boot = true;
        assert!(config.validate().is_err());
        config.boot.secure_boot = false;
        config.storage.encryption = Encryption::Luks2 { key_file: None };
        assert!(config.validate().is_err());
    }

    #[test]
    fn package_roots_prefer_the_custom_list() {
        let mut config = InstallConfig {
            profile: Profile::Desktop,
            ..InstallConfig::default()
        };
        config.system.kernel = "linux-lts".to_string();
        let roots = config.package_roots();
        assert!(roots.iter().any(|p| p == "plasma-meta"));
        assert!(roots.iter().any(|p| p == "linux-lts"));

        config.packages.base = vec!["base".to_string()];
        let roots = config.package_roots();
        assert_eq!(roots, ["base", "linux-lts"]);
    }
}
