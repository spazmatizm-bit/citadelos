//! CitadelOS installer (citstrap v2).
//!
//! The installer is intentionally layered:
//!
//! * [`model`] holds one validated [`model::InstallConfig`];
//! * [`spec`] parses schema-2 and legacy image specs into that config;
//! * [`storage`] turns the storage section into auditable command plans;
//! * [`download`] fetches packages with resume, verification and parallelism;
//! * [`journal`] records progress so a failed install can be resumed;
//! * [`tui`] provides the guided full-screen wizard;
//! * [`rootfs`] and [`plan`] are the proven system/package builders.
//!
//! Everything destructive runs from the same config, so `--dry-run`,
//! `--print-plan` and the TUI exercise exactly the code path an unattended
//! install does.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use colored::Colorize;

pub mod bootstrap;
pub mod chroot;
pub mod disk;
pub mod download;
pub mod journal;
pub mod model;
pub mod plan;
pub mod rootfs;
pub mod spec;
pub mod state;
pub mod storage;
pub mod tui;

use journal::{Journal, Step};
use model::{Bootloader, Encryption, Firmware, InstallConfig, Profile, RepoSpec, RootFs, Swap};
use spec::Overrides;
use storage::StoragePlan;

fn list_disks() {
    let disks = storage::discover_disks();
    if disks.is_empty() {
        println!("No installable block devices were found.");
        return;
    }
    println!(
        "{:<14} {:>8}  {:<10} {:<5}",
        "DEVICE", "SIZE", "MEDIA", "MODEL"
    );
    for disk in disks {
        println!(
            "{:<14} {:>7.1}G  {:<10} {}",
            disk.path,
            disk.size_gib(),
            if disk.rotational { "disk" } else { "ssd" },
            disk.model
        );
    }
}

fn detect_firmware() -> Firmware {
    match disk::detect_firmware() {
        disk::Firmware::Uefi => Firmware::Uefi,
        disk::Firmware::Bios => Firmware::Bios,
    }
}

fn disk_firmware(firmware: Firmware) -> disk::Firmware {
    match firmware {
        Firmware::Uefi => disk::Firmware::Uefi,
        Firmware::Bios => disk::Firmware::Bios,
    }
}

fn apply_args(
    config: &mut InstallConfig,
    args: &bootstrap::Args,
    _spec_dir: Option<&Path>,
) -> Result<(), String> {
    let packages = split_list(&args.packages);
    let services = split_list(&args.services);
    let overrides = Overrides {
        disk: args.disk.clone(),
        root_fs: args.fs.as_deref().map(RootFs::parse).transpose()?,
        profile: args.profile.as_deref().map(Profile::parse).transpose()?,
        hostname: args.hostname.clone(),
        username: args.username.clone(),
        root_password: args.root_password.clone(),
        user_password: args.user_password.clone(),
        timezone: args.timezone.clone(),
        locale: args.locale.clone(),
        keymap: args.keymap.clone(),
        init: args.init.clone(),
        kernel: args.kernel.clone(),
        bootloader: args
            .bootloader
            .as_deref()
            .map(parse_bootloader)
            .transpose()?,
        secure_boot: if args.secure_boot { Some(true) } else { None },
        lvm: if args.lvm { Some(true) } else { None },
        btrfs_subvolumes: if args.btrfs_subvolumes {
            Some(true)
        } else {
            None
        },
        swap: args.swap.as_deref().map(parse_swap).transpose()?,
        offline: if args.offline { Some(true) } else { None },
        encryption: if args.encrypt {
            Some(Encryption::Luks2 {
                key_file: args.luks_key.as_ref().map(PathBuf::from),
            })
        } else {
            None
        },
        packages: if packages.is_empty() {
            None
        } else {
            Some(packages)
        },
        services: if services.is_empty() {
            None
        } else {
            Some(services)
        },
        mirrors: if args.mirrors.is_empty() {
            None
        } else {
            Some(args.mirrors.clone())
        },
        dualboot: if args.dualboot { Some(true) } else { None },
        esp_partition: args.esp.clone(),
        reuse_root_partition: args.root_partition.clone(),
        root_size_mib: args.root_size,
        ..Overrides::default()
    };
    overrides.apply(config);
    if !config.storage.dualboot
        && (args.esp.is_some() || args.root_partition.is_some() || args.root_size.is_some())
    {
        return Err("--esp, --root-partition and --root-size require --dualboot".to_string());
    }

    if args.bios {
        config.storage.firmware = Firmware::Bios;
    } else if args.uefi {
        config.storage.firmware = Firmware::Uefi;
    } else if args.disk.is_some() || args.spec.is_some() {
        // A spec may set firmware; only auto-detect when the spec is silent.
        if config.storage.disk.is_empty() || args.disk.is_some() {
            config.storage.firmware = detect_firmware();
        }
    }
    if args.allow_removable {
        config.storage.allow_removable = true;
    }
    if let Some(repos) = &args.repos {
        apply_repos(config, repos)?;
    }
    config.target = PathBuf::from(args.target.clone().unwrap_or_else(|| "/mnt".to_string()));
    config.cache = PathBuf::from(
        args.cache
            .clone()
            .unwrap_or_else(|| "/var/cache/citstrap".to_string()),
    );
    Ok(())
}

fn apply_repos(config: &mut InstallConfig, value: &str) -> Result<(), String> {
    let defaults = spec::known_repos();
    let mut selected: BTreeMap<String, RepoSpec> = BTreeMap::new();
    for name in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(repo) = defaults.get(name) {
            selected.insert(name.to_string(), repo.clone());
            continue;
        }
        let loaded = crate::config::Config::load();
        if let Some(repo) = loaded.repos.iter().find(|repo| repo.name == name) {
            selected.insert(
                name.to_string(),
                RepoSpec {
                    url: repo.url.clone(),
                    kind: repo.repo_type.clone(),
                    enabled: true,
                    priority: 0,
                    suite: repo.suite.clone(),
                    distro: repo.distro.clone(),
                    version: repo.version.clone(),
                },
            );
        } else {
            return Err(format!(
                "unknown repository '{name}' (not in the spec and not in /etc/cit.conf)"
            ));
        }
    }
    if selected.is_empty() {
        return Err("--repos was empty".to_string());
    }
    config.repos = selected;
    Ok(())
}

fn parse_bootloader(value: &str) -> Result<Bootloader, String> {
    match value.to_ascii_lowercase().as_str() {
        "grub" => Ok(Bootloader::Grub),
        "systemd-boot" | "systemd" | "sd-boot" => Ok(Bootloader::SystemdBoot),
        "refind" => Ok(Bootloader::Refind),
        other => Err(format!(
            "unknown bootloader '{other}' (use grub, systemd-boot or refind)"
        )),
    }
}

fn parse_swap(value: &str) -> Result<Swap, String> {
    let (kind, size) = match value.split_once(':') {
        Some((kind, size)) => (
            kind,
            Some(
                size.parse::<u64>()
                    .map_err(|_| format!("invalid swap size '{size}'"))?,
            ),
        ),
        None => (value, None),
    };
    match kind.to_ascii_lowercase().as_str() {
        "none" | "off" => Ok(Swap::None),
        "file" => Ok(Swap::File {
            size_mib: size.unwrap_or(4096),
        }),
        "partition" | "part" => Ok(Swap::Partition {
            size_mib: size.unwrap_or(4096),
        }),
        "zram" => Ok(Swap::Zram {
            size_mib: size.unwrap_or(2048),
        }),
        other => Err(format!(
            "unknown swap kind '{other}' (use none, file, partition or zram)"
        )),
    }
}

fn split_list(values: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for value in values {
        for item in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if seen.insert(item.to_string()) {
                out.push(item.to_string());
            }
        }
    }
    out
}

fn print_plan(config: &InstallConfig, plan: &StoragePlan, storage_mode: bool) {
    println!("{}", ":: CitadelOS bootstrap plan".bold().cyan());
    if storage_mode {
        println!("   disk        {}", config.storage.disk);
        if config.storage.dualboot {
            println!("   mode        dual-boot (existing partitions are preserved)");
            println!(
                "   ESP         {} ({})",
                plan.esp,
                if plan.esp.is_empty() {
                    "not used".to_string()
                } else if plan.esp_new {
                    "new, will be formatted".to_string()
                } else {
                    "existing, preserved".to_string()
                }
            );
            println!("   root        {}", plan.root_partition);
        }
    } else {
        println!("   disk        (already mounted; no partitioning)");
        if !config.storage.disk.is_empty() {
            println!("   boot disk   {}", config.storage.disk);
        }
    }
    println!(
        "   firmware    {}   filesystem {}   init {}",
        config.storage.firmware.as_str(),
        config.storage.root_fs.as_str(),
        config.system.init
    );
    println!(
        "   encryption  {}{}",
        if plan.encrypted() { "LUKS2" } else { "none" },
        if config.storage.lvm { " + LVM" } else { "" }
    );
    println!(
        "   btrfs subvolumes {}   swap {}",
        if plan.btrfs_subvolumes() { "yes" } else { "no" },
        describe_swap(&config.storage.swap)
    );
    println!("   profile     {}", config.profile.as_str());
    println!("   hostname    {}", config.system.hostname);
    println!("   bootloader  {}", config.boot.bootloader.as_str());
    println!("   target      {}", config.target.display());
    println!("   cache       {}", config.cache.display());
    println!();
    if storage_mode {
        println!("{}", "Partition commands:".bold());
        if config.storage.dualboot {
            let commands = storage::dualboot_partition_commands(plan);
            if commands.is_empty() {
                println!("   (no new partitions; existing partitions are reused)");
            } else {
                println!("   $ sfdisk --append {} <<'EOF'", plan.config.disk);
                for line in storage::dualboot_partition_script(plan).lines() {
                    println!("     {line}");
                }
                println!("   EOF");
                for command in commands.iter().skip(1) {
                    println!("   $ {}", command.join(" "));
                }
            }
        } else {
            for command in storage::partition_commands(plan) {
                println!("   $ {}", command.join(" "));
            }
        }
        println!("{}", "Format commands:".bold());
        for command in storage::format_commands(plan) {
            println!("   $ {}", command.join(" "));
        }
    }
    println!("{}", "Mount commands:".bold());
    if storage_mode {
        for command in storage::mount_commands(plan, &config.target.to_string_lossy()) {
            println!("   $ {}", command.join(" "));
        }
    } else {
        println!("   (target already mounted; left untouched)");
        if !plan.esp.is_empty() {
            println!("   ESP source  {}", plan.esp);
        }
        println!("   root source {}", plan.root_partition);
    }
    println!("{}", "Packages:".bold());
    let roots = config.package_roots();
    println!("   {} explicit roots", roots.len());
    for package in roots {
        println!("     - {package}");
    }
}

fn describe_swap(swap: &Swap) -> String {
    match swap {
        Swap::None => "none".to_string(),
        Swap::File { size_mib } => format!("file {size_mib} MiB"),
        Swap::Partition { size_mib } => format!("partition {size_mib} MiB"),
        Swap::Zram { size_mib } => format!("zram {size_mib} MiB"),
    }
}

/// A LUKS2 install without a key file needs a passphrase. Read it from the
/// environment in unattended mode, or prompt once in interactive mode.
fn prepare_encryption_with(config: &InstallConfig, assume_yes: bool) -> Result<(), String> {
    if config.dry_run || !config.storage.encryption.enabled() {
        return Ok(());
    }
    if config.storage.encryption.key_file().is_some() {
        return Ok(());
    }
    let present = std::env::var("CITSTRAP_LUKS_PASSPHRASE")
        .ok()
        .filter(|value| !value.is_empty());
    if present.is_some() {
        return Ok(());
    }
    if assume_yes {
        return Err(
            "LUKS2 needs CITSTRAP_LUKS_PASSPHRASE or --luks-key when --yes is used".to_string(),
        );
    }
    let passphrase = read_password("LUKS passphrase: ")?;
    if passphrase.is_empty() {
        return Err("LUKS passphrase must not be empty".to_string());
    }
    let repeat = read_password("Repeat LUKS passphrase: ")?;
    if passphrase != repeat {
        return Err("LUKS passphrases do not match".to_string());
    }
    std::env::set_var("CITSTRAP_LUKS_PASSPHRASE", passphrase);
    Ok(())
}

fn system_config(config: &InstallConfig, firmware: disk::Firmware) -> rootfs::SystemConfig {
    rootfs::SystemConfig {
        hostname: config.system.hostname.clone(),
        username: config.system.username.clone(),
        root_password: config.system.root_password.clone(),
        user_password: config.system.user_password.clone(),
        timezone: config.system.timezone.clone(),
        locale: config.system.locale.clone(),
        keymap: config.system.keymap.clone(),
        init: config.system.init.clone(),
        root_fs: config.storage.root_fs.as_str().to_string(),
        kernel: config.system.kernel.clone(),
        firmware,
        dualboot: config.storage.dualboot,
    }
}

fn step(label: &str) -> Result<(), String> {
    println!("{}", format!(":: {label}").bold());
    Ok(())
}

fn checkpoint(journal: &mut Option<Journal>, step: Step) -> Result<(), String> {
    if let Some(journal) = journal {
        journal.complete(step)?;
    }
    Ok(())
}

fn is_mounted(target: &Path) -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/mounts") else {
        return false;
    };
    let target = target.to_string_lossy();
    mounts
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(target.as_ref()))
}

fn device_uuid(device: &str) -> Result<String, String> {
    if let Some(uuid) = device.strip_prefix("UUID=") {
        return Ok(uuid.to_string());
    }
    if let Some(label) = device.strip_prefix("LABEL=") {
        let output = std::process::Command::new("blkid")
            .args(["-L", label, "-s", "UUID", "-o", "value"])
            .output()
            .map_err(|e| format!("blkid -L {label}: {e}"))?;
        let uuid = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if uuid.is_empty() {
            return Err(format!("blkid could not resolve label {label}"));
        }
        return Ok(uuid);
    }
    disk::uuid(device)
}

fn disk_uuids(plan: &StoragePlan, dry: bool) -> Result<(String, String, Option<String>), String> {
    if dry {
        return Ok((
            "dry-run-root".to_string(),
            if plan.esp.is_empty() {
                String::new()
            } else {
                "dry-run-esp".to_string()
            },
            plan.swap_partition
                .as_ref()
                .map(|_| "dry-run-swap".to_string()),
        ));
    }
    let root = device_uuid(&plan.root_partition)?;
    let esp = if plan.esp.is_empty() {
        String::new()
    } else {
        device_uuid(&plan.esp)?
    };
    let swap = match &plan.swap_partition {
        Some(device) => Some(device_uuid(device)?),
        None => None,
    };
    Ok((root, esp, swap))
}

fn preflight_storage(plan: &StoragePlan) -> Result<(), String> {
    let mut required = vec!["tar", "chroot", "mount", "umount", "blkid"];
    if plan.config.dualboot {
        required.push("sfdisk");
    } else if disk::command_exists("sgdisk") {
        required.push("sgdisk");
    } else {
        required.push("parted");
    }
    required.push(plan.config.root_fs.mkfs_tool());
    if plan.swap_partition.is_some() {
        required.push("mkswap");
    }
    if plan.encrypted() {
        required.push("cryptsetup");
    }
    if plan.lvm() {
        required.extend(["pvcreate", "vgcreate", "lvcreate"]);
    }
    if plan.btrfs_subvolumes() {
        required.push("btrfs");
    }
    for tool in required {
        if !disk::command_exists(tool) {
            return Err(format!(
                "missing host tool `{tool}`; install it before running cit-bootstrap"
            ));
        }
    }
    Ok(())
}

fn package_filename(package: &crate::repo::Package) -> String {
    package.filename.clone().unwrap_or_else(|| {
        format!(
            "{}-{}-{}.pkg.tar.zst",
            package.name,
            package.version,
            crate::arch::arch()
        )
    })
}

fn repo_configs(config: &InstallConfig) -> Vec<crate::config::RepoConfig> {
    config
        .repos
        .iter()
        .filter(|(_, repo)| repo.enabled)
        .filter_map(|(name, repo)| {
            if repo.kind != "arch" {
                eprintln!(
                    "   ! skipping '{}': cit-bootstrap installs from Arch-style repositories",
                    name
                );
                return None;
            }
            Some(crate::config::RepoConfig {
                name: name.clone(),
                url: repo.url.clone(),
                repo_type: repo.kind.clone(),
                enabled: Some(true),
                suite: repo.suite.clone(),
                distro: repo.distro.clone(),
                version: repo.version.clone(),
            })
        })
        .collect()
}

/// Drop packages named in `[packages] exclude` from the candidate set. If one
/// of them is still required, resolution fails loudly instead of silently
/// pulling in a package the spec explicitly rejected.
fn filter_excluded(
    packages: Vec<crate::repo::Package>,
    exclude: &[String],
) -> Vec<crate::repo::Package> {
    if exclude.is_empty() {
        return packages;
    }
    let excluded: std::collections::HashSet<&str> = exclude.iter().map(String::as_str).collect();
    packages
        .into_iter()
        .filter(|package| !excluded.contains(package.name.as_str()))
        .collect()
}

fn resolve_packages(
    config: &InstallConfig,
) -> Result<(Vec<crate::repo::Package>, BTreeMap<String, String>), String> {
    if config.offline {
        std::env::set_var("CIT_OFFLINE", "1");
    }
    let repos = repo_configs(config);
    if repos.is_empty() {
        return Err("no Arch-style repositories are configured for the installer".to_string());
    }

    let mut all_packages = Vec::new();
    for repo in &repos {
        let packages = crate::repo::load_repo_packages(repo, false);
        if packages.is_empty() {
            eprintln!("   ! repository '{}' returned no packages", repo.name);
        }
        all_packages.extend(packages);
    }
    all_packages = filter_excluded(all_packages, &config.packages.exclude);

    let mut roots = config.package_roots();
    if !roots.iter().any(|package| package == &config.system.kernel) {
        roots.push(config.system.kernel.clone());
    }
    match config.boot.bootloader {
        Bootloader::Grub => roots.push("grub".to_string()),
        Bootloader::Refind => roots.push("refind".to_string()),
        Bootloader::SystemdBoot => {
            // Arch ships systemd-boot in `systemd`; Artix calls the same
            // implementation `egummiboot`. Keep supporting both families.
            let package = if all_packages.iter().any(|p| p.name == "egummiboot") {
                "egummiboot"
            } else {
                "systemd"
            };
            roots.push(package.to_string());
        }
    }
    if config.storage.firmware == Firmware::Uefi {
        roots.push("efibootmgr".to_string());
    }
    if !roots.iter().any(|pkg| pkg == "dracut") {
        roots.push("mkinitcpio".to_string());
    }
    if config.boot.secure_boot {
        roots.push("sbctl".to_string());
    }
    if config.storage.encryption.enabled() {
        roots.push("cryptsetup".to_string());
    }
    if config.storage.lvm {
        roots.push("lvm2".to_string());
    }
    if config.storage.root_fs == RootFs::Btrfs {
        roots.push("btrfs-progs".to_string());
    }
    if config.storage.root_fs == RootFs::Xfs {
        roots.push("xfsprogs".to_string());
    }
    if matches!(config.storage.swap, Swap::Zram { .. }) {
        if config.system.init == "systemd" {
            roots.push("zram-generator".to_string());
        } else {
            roots.push("zramen-runit".to_string());
        }
    }
    if config.storage.dualboot {
        roots.push("os-prober".to_string());
        // `grub-mount`, used by os-prober to inspect other operating
        // systems, links against libfuse3.  Pull it in explicitly because it
        // is not always a declared dependency of the grub/os-prober packages.
        roots.push("fuse3".to_string());
    }

    let mut seen = std::collections::HashSet::new();
    roots.retain(|package| seen.insert(package.clone()));

    let selected =
        plan::resolve(&roots, &all_packages, Some(&config.system.init)).map_err(|error| {
            let names: Vec<&str> = repos.iter().map(|repo| repo.name.as_str()).collect();
            format!(
                "unresolved dependencies: {} (searched: {})",
                error.missing.join(", "),
                names.join(", ")
            )
        })?;

    let urls: BTreeMap<String, String> = repos
        .into_iter()
        .map(|repo| (repo.name, repo.url))
        .collect();
    Ok((selected, urls))
}

fn extract_packages(
    archives: &[(crate::repo::Package, PathBuf)],
    config: &InstallConfig,
    dry: bool,
) -> Result<(), String> {
    use indicatif::{ProgressBar, ProgressStyle};

    let progress = ProgressBar::new(archives.len() as u64);
    progress.set_style(
        ProgressStyle::with_template(
            "  {spinner} [{elapsed_precise}] [{bar:32}] {pos}/{len} {msg}",
        )
        .unwrap()
        .progress_chars("=>-"),
    );

    for (package, path) in archives {
        progress.set_message(format!("{}-{}", package.name, package.version));
        rootfs::run_scriptlet(path, package, &config.target, "pre_install", dry)?;
        rootfs::extract_package(path, &config.target, dry)?;
        rootfs::run_scriptlet(path, package, &config.target, "post_install", dry)?;
        progress.inc(1);
    }
    progress.finish_with_message("packages installed");
    Ok(())
}

/// Copy the spec's `[files]` entries into the new system.
fn apply_files(
    config: &InstallConfig,
    spec_dir: Option<&Path>,
    target: &Path,
    dry: bool,
) -> Result<(), String> {
    for (destination, source) in &config.files {
        if !destination.starts_with('/') {
            return Err(format!(
                "[files] destination '{destination}' must be an absolute path"
            ));
        }
        if destination.split('/').any(|part| part == "..") {
            return Err(format!(
                "[files] destination '{destination}' must not contain '..'"
            ));
        }
        let source_path = Path::new(source);
        let source_path = if source_path.is_absolute() {
            source_path.to_path_buf()
        } else if let Some(dir) = spec_dir {
            dir.join(source_path)
        } else {
            source_path.to_path_buf()
        };
        if !source_path.exists() {
            eprintln!(
                "   ! [files] source {} does not exist; skipping {destination}",
                source_path.display()
            );
            continue;
        }
        let destination_path = target.join(destination.trim_start_matches('/'));
        if dry {
            println!(
                "   copy {} -> {}",
                source_path.display(),
                destination_path.display()
            );
            continue;
        }
        if let Some(parent) = destination_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        std::fs::copy(&source_path, &destination_path).map_err(|e| {
            format!(
                "cannot copy {} to {}: {e}",
                source_path.display(),
                destination_path.display()
            )
        })?;
    }
    Ok(())
}

fn collect_efi_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_efi_files(&path, out);
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("efi"))
        {
            out.push(path);
        }
    }
}

/// Enroll Secure Boot keys and sign every EFI binary and kernel with sbctl.
fn apply_secure_boot(root: &Path, dry_run: bool) -> Result<(), String> {
    println!("   enrolling Secure Boot keys with sbctl");
    if dry_run {
        println!("   $ chroot {} sbctl create-keys", root.display());
        println!(
            "   $ chroot {} sbctl enroll-keys --microsoft",
            root.display()
        );
        println!("   $ sbctl sign -s <every EFI binary and vmlinuz-*>");
        return Ok(());
    }
    if !rootfs::target_command_pub(root, "sbctl") {
        return Err(
            "secure boot requested but the target has no `sbctl`; add it to [packages] or use --package sbctl"
                .to_string(),
        );
    }
    rootfs::chroot(root, "sbctl create-keys", false)?;
    rootfs::chroot(root, "sbctl enroll-keys --microsoft", false)?;

    let mut targets = Vec::new();
    collect_efi_files(&root.join("boot/EFI"), &mut targets);
    if let Ok(entries) = std::fs::read_dir(root.join("boot")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("vmlinuz-") {
                targets.push(entry.path());
            }
        }
    }
    targets.sort();
    targets.dedup();

    for full in &targets {
        let Ok(relative) = full.strip_prefix(root) else {
            continue;
        };
        let in_root = format!("/{}", relative.to_string_lossy());
        let command = format!("sbctl sign -s {}", rootfs::shell_single_quote(&in_root));
        rootfs::chroot(root, &command, false)?;
    }
    if targets.is_empty() {
        eprintln!("   ! no EFI binaries were found under /boot/EFI; nothing was signed");
    }
    println!(
        "   {} Secure Boot keys enrolled; enable Setup Mode/your keys in firmware",
        "✓".green()
    );
    Ok(())
}

fn read_password(prompt: &str) -> Result<String, String> {
    use std::os::fd::AsRawFd;
    let stdin = std::io::stdin();
    let fd = stdin.as_raw_fd();
    let is_tty = unsafe { libc::isatty(fd) } == 1;

    let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
    if is_tty {
        unsafe {
            libc::tcgetattr(fd, &mut original);
        }
        let mut hidden = original;
        hidden.c_lflag &= !libc::ECHO;
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &hidden);
        }
    }

    print!("{}", prompt);
    std::io::stdout().flush().ok();
    let mut input = String::new();
    let read = std::io::stdin().read_line(&mut input);

    if is_tty {
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &original);
        }
        println!();
    }
    read.map_err(|e| format!("cannot read password: {}", e))?;
    Ok(input.trim_end_matches(['\n', '\r']).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_kinds_round_trip() {
        assert_eq!(parse_swap("none").unwrap(), Swap::None);
        assert_eq!(
            parse_swap("file:2048").unwrap(),
            Swap::File { size_mib: 2048 }
        );
        assert_eq!(
            parse_swap("partition").unwrap(),
            Swap::Partition { size_mib: 4096 }
        );
        assert_eq!(
            parse_swap("zram:512").unwrap(),
            Swap::Zram { size_mib: 512 }
        );
        assert!(parse_swap("floppy").is_err());
    }

    #[test]
    fn bootloaders_are_named_consistently() {
        assert_eq!(parse_bootloader("grub").unwrap(), Bootloader::Grub);
        assert_eq!(
            parse_bootloader("systemd-boot").unwrap(),
            Bootloader::SystemdBoot
        );
        assert_eq!(parse_bootloader("refind").unwrap(), Bootloader::Refind);
        assert!(parse_bootloader("lilo").is_err());
    }

    #[test]
    fn package_lists_are_split_and_deduplicated() {
        let values = vec![
            "base,systemd".to_string(),
            "base".to_string(),
            "nano".to_string(),
        ];
        assert_eq!(split_list(&values), ["base", "systemd", "nano"]);
    }

    fn package(name: &str) -> crate::repo::Package {
        crate::repo::Package {
            name: name.to_string(),
            version: "1.0-1".to_string(),
            repo: "artix/system".to_string(),
            size: None,
            license: None,
            dependencies: Vec::new(),
            provides: Vec::new(),
            filename: None,
            sha256: None,
            groups: Vec::new(),
            conflicts: Vec::new(),
        }
    }

    #[test]
    fn excluded_packages_are_removed_from_the_candidate_set() {
        let packages = vec![
            package("base"),
            package("systemd"),
            package("elogind-runit"),
        ];
        let filtered = filter_excluded(packages, &["systemd".to_string()]);
        let names: Vec<&str> = filtered.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["base", "elogind-runit"]);
    }
}
