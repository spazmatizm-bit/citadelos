//! `cit-chroot` — configure a bootstrapped CitadelOS root and install the
//! bootloader.
//!
//! It reads the state written by `cit-bootstrap`, prepares users, initramfs,
//! bootloader and services, and runs target commands through chroot. The
//! target is left mounted unless `--unmount` is passed.

use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Parser;
use colored::Colorize;

use super::journal::{Journal, Step};
use super::model::{Bootloader, Encryption, Firmware, InstallConfig, Profile, RootFs, Swap};
use super::state::{self, InstallState};
use super::{disk, rootfs, storage};

#[derive(Parser, Debug)]
#[command(
    name = "cit-chroot",
    version,
    about = "Configure a bootstrapped CitadelOS root",
    long_about = "Finish a cit-bootstrap installation: system identity, users, \
                  initramfs, bootloader, Secure Boot and services."
)]
pub struct Args {
    /// Mounted target directory (default /mnt, or the path recorded by cit-bootstrap).
    #[arg(long)]
    pub target: Option<String>,

    /// Explicit state file (default <target>/etc/citstrap/install.toml).
    #[arg(long)]
    pub state: Option<String>,

    /// Fallback spec when no install state exists.
    #[arg(long)]
    pub spec: Option<String>,

    /// Package cache / journal directory.
    #[arg(long)]
    pub cache: Option<String>,

    /// Boot disk used for GRUB when it was not recorded by cit-bootstrap.
    #[arg(long)]
    pub disk: Option<String>,

    /// Override the bootloader: grub, systemd-boot or refind.
    #[arg(long)]
    pub bootloader: Option<String>,

    /// Enroll Secure Boot keys and sign the boot chain with sbctl.
    #[arg(long)]
    pub secure_boot: bool,

    /// Enable a service (systemd unit or runit service; repeatable).
    #[arg(long = "service", value_name = "SERVICE")]
    pub services: Vec<String>,

    /// Override the kernel package name.
    #[arg(long)]
    pub kernel: Option<String>,

    #[arg(long)]
    pub root_password: Option<String>,

    #[arg(long)]
    pub user_password: Option<String>,

    /// Override the root filesystem type used for hooks/fstab options.
    #[arg(long)]
    pub fs: Option<String>,

    /// Add LUKS2 initramfs hooks and unlock the container with --mount.
    #[arg(long)]
    pub encrypt: bool,

    /// Key file for --encrypt when unlocking with --mount.
    #[arg(long, value_name = "PATH")]
    pub luks_key: Option<String>,

    /// Add LVM initramfs hooks.
    #[arg(long)]
    pub lvm: bool,

    /// Add Btrfs subvolume fstab entries and rootflags.
    #[arg(long)]
    pub btrfs_subvolumes: bool,

    /// Prefer BIOS/legacy boot.
    #[arg(long, conflicts_with = "uefi")]
    pub bios: bool,

    /// Prefer UEFI boot.
    #[arg(long)]
    pub uefi: bool,

    /// Try to re-open LUKS/LVM and mount the target from the recorded storage plan.
    #[arg(long)]
    pub mount: bool,

    /// Unmount the target (and close LUKS/LVM) after configuration.
    #[arg(long)]
    pub unmount: bool,

    /// Open an interactive shell in the target instead of configuring it.
    #[arg(long)]
    pub shell: bool,

    /// Show what would be done without changing the target.
    #[arg(long)]
    pub dry_run: bool,

    /// Never prompt.
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Resume configuration steps from the chroot journal.
    #[arg(long)]
    pub resume: bool,

    /// Print the chroot plan and exit.
    #[arg(long)]
    pub print_plan: bool,
}

pub fn run_cli() -> i32 {
    let args = Args::parse();
    match run(&args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{} {}", "error:".red().bold(), error);
            1
        }
    }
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

fn load_state(args: &Args, target: &Path, cache: Option<&Path>) -> Result<InstallState, String> {
    if let Some(path) = &args.state {
        return InstallState::load(Path::new(path));
    }
    if let Some(path) = state::discover(target, cache) {
        return InstallState::load(&path);
    }
    if let Some(spec) = &args.spec {
        let config = InstallConfig::from_spec_file(
            Path::new(spec),
            target.to_path_buf(),
            cache
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("/var/cache/citstrap")),
        )?;
        let mut state = InstallState::new(
            &config,
            target.to_path_buf(),
            config.cache.clone(),
            Path::new(spec).parent().map(Path::to_path_buf),
            !config.storage.disk.is_empty(),
        );
        state.bootstrap_complete = true;
        return Ok(state);
    }
    Err(format!(
        "no install state found for {}; run cit-bootstrap first or pass --state FILE",
        target.display()
    ))
}

pub fn run(args: &Args) -> Result<(), String> {
    if !args.dry_run && !args.print_plan && !crate::citadel::is_root() {
        return Err("must run as root (or pass --dry-run)".to_string());
    }

    let cache_arg = args.cache.as_ref().map(PathBuf::from);
    let target = PathBuf::from(args.target.clone().unwrap_or_else(|| "/mnt".to_string()));

    let mut state = load_state(args, &target, cache_arg.as_deref())?;
    let target = args.target.as_ref().map(PathBuf::from).unwrap_or_else(|| {
        if state.target.as_os_str().is_empty() {
            PathBuf::from("/mnt")
        } else {
            state.target.clone()
        }
    });
    let cache = cache_arg.unwrap_or_else(|| {
        if state.cache.as_os_str().is_empty() {
            PathBuf::from("/var/cache/citstrap")
        } else {
            state.cache.clone()
        }
    });

    state.config.target = target.clone();
    state.config.cache = cache.clone();

    let storage_mode = state.storage_mode;
    let saved_plan = state.plan.clone();
    let spec_dir = state.spec_dir.clone();
    let config = &mut state.config;
    if let Some(disk) = &args.disk {
        config.storage.disk = disk.clone();
    }
    if let Some(fs) = &args.fs {
        config.storage.root_fs = RootFs::parse(fs)?;
    }
    if let Some(bootloader) = &args.bootloader {
        config.boot.bootloader = parse_bootloader(bootloader)?;
    }
    if args.secure_boot {
        config.boot.secure_boot = true;
    }
    if args.encrypt {
        config.storage.encryption = Encryption::Luks2 {
            key_file: args.luks_key.as_ref().map(PathBuf::from),
        };
    }
    if args.lvm {
        config.storage.lvm = true;
    }
    if args.btrfs_subvolumes {
        config.storage.btrfs_subvolumes = true;
    }
    if let Some(kernel) = &args.kernel {
        config.system.kernel = kernel.clone();
    }
    if let Some(password) = &args.root_password {
        config.system.root_password = password.clone();
    }
    if let Some(password) = &args.user_password {
        config.system.user_password = password.clone();
    }
    if args.bios {
        config.storage.firmware = Firmware::Bios;
    } else if args.uefi {
        config.storage.firmware = Firmware::Uefi;
    }
    for service in super::split_list(&args.services) {
        if !config.services.iter().any(|existing| existing == &service) {
            config.services.push(service);
        }
    }
    config.dry_run = args.dry_run;
    config.assume_yes = args.yes;
    config.resume = args.resume;
    config.validate()?;

    let target_string = target.to_string_lossy().to_string();
    let mut mounted = super::is_mounted(&target);

    if !mounted && args.mount && state.storage_mode && !args.print_plan {
        super::prepare_encryption_with(config, args.yes)?;
        let plan = resolve_plan(config, saved_plan.as_ref(), &target_string, storage_mode)?;
        storage::activate_existing(&plan, &target_string, args.dry_run)?;
        if !args.dry_run {
            mounted = super::is_mounted(&target);
        }
    }

    if args.shell {
        if !mounted && !args.dry_run {
            return Err(format!(
                "target '{}' is not mounted; mount it first (or use --mount with a guided install state)",
                target.display()
            ));
        }
        if !args.dry_run {
            rootfs::mount_virtual_filesystems(&target, false)?;
        }
        if args.dry_run {
            println!("   $ chroot {} /bin/bash", target.display());
        } else {
            let status = Command::new("chroot")
                .arg(&target)
                .arg("/bin/bash")
                .status()
                .map_err(|e| format!("chroot {}: {e}", target.display()))?;
            let _ = rootfs::unmount_virtual_filesystems(&target, false);
            if !status.success() {
                return Err(format!("chroot shell exited with {status}"));
            }
        }
        return Ok(());
    }

    if !mounted && !args.dry_run && !args.print_plan {
        return Err(format!(
            "target '{}' is not mounted; mount it first, or pass --mount to use the recorded layout",
            target.display()
        ));
    }

    let plan = resolve_plan(config, saved_plan.as_ref(), &target_string, storage_mode)?;

    if args.print_plan {
        print_chroot_plan(config, &plan, storage_mode);
        return Ok(());
    }

    let result = chroot_steps(config, &plan, spec_dir.as_deref(), args);
    if result.is_err() && !config.dry_run {
        let _ = rootfs::unmount_virtual_filesystems(&target, false);
    }
    result
}

fn resolve_plan(
    config: &InstallConfig,
    saved_plan: Option<&storage::StoragePlan>,
    target: &str,
    storage_mode: bool,
) -> Result<storage::StoragePlan, String> {
    if storage_mode {
        if let Some(plan) = saved_plan.filter(|plan| plan.config.dualboot) {
            let mut plan = plan.clone();
            plan.config = config.storage.clone();
            return Ok(plan);
        }
        storage::build_plan(&config.storage)
    } else {
        storage::plan_from_mounts(&config.storage, target, config.dry_run)
    }
}

fn print_chroot_plan(config: &InstallConfig, plan: &storage::StoragePlan, storage_mode: bool) {
    println!("{}", ":: CitadelOS chroot plan".bold().cyan());
    println!("   target      {}", config.target.display());
    println!(
        "   storage     {}",
        if storage_mode {
            if config.storage.dualboot {
                format!(
                    "dual-boot on {} (existing partitions preserved)",
                    config.storage.disk
                )
            } else {
                format!("guided ({})", config.storage.disk)
            }
        } else {
            format!("already mounted (root {})", plan.root_partition)
        }
    );
    println!(
        "   bootloader  {}   kernel {}   init {}",
        config.boot.bootloader.as_str(),
        config.system.kernel,
        config.system.init
    );
    println!(
        "   secure boot {}   profile {}",
        if config.boot.secure_boot { "yes" } else { "no" },
        config.profile.as_str()
    );
    println!(
        "   encryption  {}   lvm {}   btrfs subvolumes {}",
        if plan.encrypted() { "LUKS2" } else { "none" },
        if plan.lvm() { "yes" } else { "no" },
        if plan.btrfs_subvolumes() { "yes" } else { "no" }
    );
    println!("   hostname    {}", config.system.hostname);
    println!("   user        {}", config.system.username);
    println!("   services    {}", config.services.join(", "));
}

fn chroot_steps(
    config: &InstallConfig,
    plan: &storage::StoragePlan,
    spec_dir: Option<&Path>,
    args: &Args,
) -> Result<(), String> {
    let dry = config.dry_run;
    let target = config.target.to_string_lossy().to_string();
    let firmware = super::disk_firmware(config.storage.firmware);

    let mut journal = if dry {
        None
    } else {
        Some(Journal::open(
            &config.cache.join("chroot.log"),
            &config.cache.join("chroot-state.json"),
            &config.storage.disk,
            args.resume,
        )?)
    };

    if !dry {
        rootfs::mount_virtual_filesystems(&config.target, false)?;
    }

    // ------------------------------------------------------------ configure
    if !journal
        .as_ref()
        .map(|journal| journal.is_complete(Step::Configure))
        .unwrap_or(false)
    {
        super::step("Configuring system")?;
        let (root_uuid, esp_uuid, swap_uuid) = super::disk_uuids(plan, dry)?;
        let mut cmdline = storage::kernel_cmdline(plan, &root_uuid);
        if let Some(init) = rootfs::init_kernel_arg(&config.system.init) {
            cmdline.push(' ');
            cmdline.push_str(init);
        }
        let root_line = storage::fstab_root(plan, &root_uuid, swap_uuid.as_deref());

        if let Swap::Zram { size_mib } = config.storage.swap {
            storage::write_zram_config(&config.target, &config.system.init, size_mib, dry)?;
        }

        let system = super::system_config(config, firmware);
        rootfs::write_system_config(
            &config.target,
            &system,
            &root_line,
            &esp_uuid,
            &cmdline,
            dry,
        )?;
        super::apply_files(config, spec_dir, &config.target, dry)?;
        rootfs::install_cit_tools(&config.target, dry)?;
        rootfs::finalize_system(&config.target, dry)?;
        super::checkpoint(&mut journal, Step::Configure)?;
    } else {
        println!("{}", ":: Resume: system already configured".bold());
    }

    // ------------------------------------------------------------ users
    if !journal
        .as_ref()
        .map(|journal| journal.is_complete(Step::Users))
        .unwrap_or(false)
    {
        super::step("Creating users")?;
        let system = super::system_config(config, firmware);
        rootfs::create_users(&config.target, &system, dry)?;
        super::checkpoint(&mut journal, Step::Users)?;
    } else {
        println!("{}", ":: Resume: users already created".bold());
    }

    // ------------------------------------------------------------ initramfs
    if !journal
        .as_ref()
        .map(|journal| journal.is_complete(Step::Initramfs))
        .unwrap_or(false)
    {
        super::step("Building initramfs")?;
        rootfs::generate_initramfs(
            &config.target,
            config.storage.root_fs.as_str(),
            &config.system.kernel,
            plan.encrypted(),
            plan.lvm(),
            config.storage.encryption.key_file(),
            dry,
        )?;
        super::checkpoint(&mut journal, Step::Initramfs)?;
    } else {
        println!("{}", ":: Resume: initramfs already built".bold());
    }

    // ------------------------------------------------------------ bootloader
    if !journal
        .as_ref()
        .map(|journal| journal.is_complete(Step::Bootloader))
        .unwrap_or(false)
    {
        super::step("Installing bootloader")?;
        let (root_uuid, _, _) = super::disk_uuids(plan, dry)?;
        let mut cmdline = storage::kernel_cmdline(plan, &root_uuid);
        if let Some(init) = rootfs::init_kernel_arg(&config.system.init) {
            cmdline.push(' ');
            cmdline.push_str(init);
        }
        let layout = disk::Layout {
            disk: config.storage.disk.clone(),
            firmware,
            esp: plan.esp.clone(),
            root: plan.root_partition.clone(),
        };
        let system = super::system_config(config, firmware);
        rootfs::install_bootloader(
            &config.target,
            &layout,
            &system,
            config.boot.bootloader.as_str(),
            &cmdline,
            dry,
        )?;
        if config.boot.secure_boot {
            super::apply_secure_boot(&config.target, dry)?;
        }
        super::checkpoint(&mut journal, Step::Bootloader)?;
    } else {
        println!("{}", ":: Resume: bootloader already installed".bold());
    }

    // ------------------------------------------------------------ services
    if !journal
        .as_ref()
        .map(|journal| journal.is_complete(Step::Services))
        .unwrap_or(false)
    {
        super::step("Enabling services")?;
        let system = super::system_config(config, firmware);
        let mut services = config.services.clone();
        if config.profile == Profile::Desktop
            && !services.iter().any(|s| s == "plasmalogin" || s == "sddm")
        {
            services.push("plasmalogin".to_string());
        }
        // systemd-zram-generator starts its device automatically from
        // /etc/systemd/zram-generator.conf; only runit needs a zramen link.
        if matches!(config.storage.swap, Swap::Zram { .. })
            && config.system.init != "systemd"
            && !services.iter().any(|s| s == "zramen")
        {
            services.push("zramen".to_string());
        }
        rootfs::enable_services(&config.target, &system, &services, dry)?;
        super::checkpoint(&mut journal, Step::Services)?;
    } else {
        println!("{}", ":: Resume: services already enabled".bold());
    }

    // ------------------------------------------------------------ finish
    super::step("Finishing")?;
    rootfs::unmount_virtual_filesystems(&config.target, dry)?;
    if args.unmount {
        storage::unmount(plan, &target, dry)?;
    }
    super::checkpoint(&mut journal, Step::Finish)?;

    println!("{}", ":: CitadelOS configuration complete.".green().bold());
    Ok(())
}
