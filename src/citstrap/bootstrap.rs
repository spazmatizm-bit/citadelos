//! `cit-bootstrap` — storage setup and base package extraction.
//!
//! This is the first half of the two-stage installer. It can either create and
//! mount a disk layout (`--disk`) or install into an already-mounted directory
//! (`--no-storage`, pacstrap style). It resolves and downloads every package
//! before touching a disk, extracts them, and writes the state that
//! `cit-chroot` consumes.

use std::path::{Path, PathBuf};

use clap::Parser;
use colored::Colorize;

use super::journal::{Journal, Step};
use super::model::InstallConfig;
use super::state::InstallState;
use super::{disk, download, rootfs, spec, storage, tui};

#[derive(Parser, Debug)]
#[command(
    name = "cit-bootstrap",
    version,
    about = "Bootstrap a CitadelOS root filesystem",
    long_about = "Create/mount the target storage and install the base package set. \
                  Follow with `cit-chroot` to configure the system and bootloader."
)]
pub struct Args {
    /// Install spec (schema 2, or a legacy image spec such as rootfs.toml).
    #[arg(long)]
    pub spec: Option<String>,

    /// Target block device, for example /dev/sda. Omit for an already-mounted target.
    #[arg(short, long)]
    pub disk: Option<String>,

    /// Root filesystem: ext4, btrfs or xfs.
    #[arg(long)]
    pub fs: Option<String>,

    /// Installation profile: minimal, desktop or custom.
    #[arg(long)]
    pub profile: Option<String>,

    /// Add an explicit package (repeatable, comma separated accepted).
    #[arg(long = "package", value_name = "PACKAGE")]
    pub packages: Vec<String>,

    /// Enable a service (systemd unit or runit service; repeatable).
    #[arg(long = "service", value_name = "SERVICE")]
    pub services: Vec<String>,

    /// Encrypt the root partition with LUKS2 (requires --disk).
    #[arg(long)]
    pub encrypt: bool,

    /// Key file used to unlock LUKS2.
    #[arg(long, value_name = "PATH")]
    pub luks_key: Option<String>,

    /// Put the root filesystem on an LVM logical volume.
    #[arg(long)]
    pub lvm: bool,

    /// Create @/@home/@log/@snapshots on a Btrfs root.
    #[arg(long)]
    pub btrfs_subvolumes: bool,

    /// Swap: none, file, partition or zram. Optionally SIZE in MiB, e.g. file:4096.
    #[arg(long, value_name = "KIND[:MIB]")]
    pub swap: Option<String>,

    /// Boot loader: grub, systemd-boot or refind.
    #[arg(long)]
    pub bootloader: Option<String>,

    /// Enroll Secure Boot keys and sign the boot chain with sbctl.
    #[arg(long)]
    pub secure_boot: bool,

    /// Mount point used while installing (default /mnt).
    #[arg(long)]
    pub target: Option<String>,

    /// Install into an already-mounted target; do not partition or format.
    #[arg(long, conflicts_with = "disk")]
    pub no_storage: bool,

    /// Unmount the target and close LUKS/LVM after bootstrapping.
    #[arg(long)]
    pub unmount: bool,

    /// Package cache and journal directory.
    #[arg(long)]
    pub cache: Option<String>,

    #[arg(long)]
    pub hostname: Option<String>,

    #[arg(long)]
    pub username: Option<String>,

    #[arg(long)]
    pub root_password: Option<String>,

    #[arg(long)]
    pub user_password: Option<String>,

    #[arg(long)]
    pub timezone: Option<String>,

    #[arg(long)]
    pub locale: Option<String>,

    #[arg(long)]
    pub keymap: Option<String>,

    #[arg(long)]
    pub init: Option<String>,

    #[arg(long)]
    pub kernel: Option<String>,

    /// Replace the spec repositories with a comma-separated list.
    #[arg(long, value_name = "NAME,NAME")]
    pub repos: Option<String>,

    /// Extra package mirror, tried after the repository URL.
    #[arg(long = "mirror", value_name = "URL")]
    pub mirrors: Vec<String>,

    /// Install only from the package cache (no network).
    #[arg(long)]
    pub offline: bool,

    /// Resume an interrupted bootstrap from its journal.
    #[arg(long)]
    pub resume: bool,

    /// Prefer BIOS/legacy boot.
    #[arg(long, conflicts_with = "uefi")]
    pub bios: bool,

    /// Prefer UEFI boot.
    #[arg(long)]
    pub uefi: bool,

    /// Allow installing to removable media.
    #[arg(long)]
    pub allow_removable: bool,

    /// Install alongside an existing OS, preserving existing partitions and
    /// allocating CitadelOS in unallocated space (or --root-partition).
    #[arg(long)]
    pub dualboot: bool,

    /// Existing ESP to reuse in dual-boot mode (default: auto-detect).
    #[arg(long, value_name = "PARTITION")]
    pub esp: Option<String>,

    /// Existing partition to format and use as the dual-boot root instead of
    /// allocating a new partition in free space.
    #[arg(long, value_name = "PARTITION")]
    pub root_partition: Option<String>,

    /// Size in MiB for the new dual-boot root partition (default: all free space).
    #[arg(long, value_name = "MIB")]
    pub root_size: Option<u64>,

    /// Parallel package downloads.
    #[arg(long)]
    pub jobs: Option<usize>,

    /// Show the plan without touching the disk or downloading.
    #[arg(long)]
    pub dry_run: bool,

    /// Never prompt; requires all answers to be provided.
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Force the full-screen wizard even when flags are supplied.
    #[arg(long)]
    pub tui: bool,

    /// List installable disks and exit.
    #[arg(long)]
    pub list_disks: bool,

    /// Print the resolved plan and exit.
    #[arg(long)]
    pub print_plan: bool,
}

pub fn run_cli() -> i32 {
    let args = Args::parse();
    if args.list_disks {
        super::list_disks();
        return 0;
    }
    match run(&args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{} {}", "error:".red().bold(), error);
            1
        }
    }
}

fn absolutize_files(config: &mut InstallConfig, spec_dir: Option<&Path>) {
    let Some(dir) = spec_dir else {
        return;
    };
    for source in config.files.values_mut() {
        let path = Path::new(source);
        if !path.is_absolute() {
            *source = dir.join(path).to_string_lossy().to_string();
        }
    }
}

pub fn run(args: &Args) -> Result<(), String> {
    if !args.dry_run && !args.print_plan && !crate::citadel::is_root() {
        return Err("must run as root (or pass --dry-run)".to_string());
    }

    let target = PathBuf::from(args.target.clone().unwrap_or_else(|| "/mnt".to_string()));
    let cache = PathBuf::from(
        args.cache
            .clone()
            .unwrap_or_else(|| "/var/cache/citstrap".to_string()),
    );

    let mut config = match &args.spec {
        Some(path) => {
            InstallConfig::from_spec_file(Path::new(path), target.clone(), cache.clone())?
        }
        None => InstallConfig {
            target: target.clone(),
            cache: cache.clone(),
            ..InstallConfig::default()
        },
    };
    if config.repos.is_empty() {
        config.repos = spec::default_repos();
    }
    let spec_dir = args
        .spec
        .as_ref()
        .and_then(|path| Path::new(path).parent().map(Path::to_path_buf));

    super::apply_args(&mut config, args, spec_dir.as_deref())?;
    absolutize_files(&mut config, spec_dir.as_deref());
    config.dry_run = args.dry_run;
    config.assume_yes = args.yes;
    config.resume = args.resume;

    let target_mounted = super::is_mounted(&config.target);
    // `--disk` selects guided storage. An explicit `--target` without `--disk`
    // (or `--no-storage`) is the pacstrap-style layout: the target must already
    // be mounted and storage is left untouched.
    let storage_mode = !args.no_storage
        && (args.disk.is_some() || (args.target.is_none() && !config.storage.disk.is_empty()));
    let has_disk = storage_mode;
    if config.storage.dualboot && !storage_mode && args.target.is_none() && !args.no_storage {
        return Err(
            "dual-boot mode requires --disk DEVICE, or use --target PATH with the root filesystem already mounted"
                .to_string(),
        );
    }
    if args.tui && config.storage.dualboot {
        return Err(
            "--tui does not support dual-boot installs; use cit-installer --dualboot or pass --dualboot with flags"
                .to_string(),
        );
    }
    let wants_wizard = args.tui
        || (!has_disk
            && !args.no_storage
            && args.target.is_none()
            && !target_mounted
            && !args.yes
            && !args.dry_run
            && !args.print_plan
            && !config.storage.dualboot
            && tui::is_interactive());
    if wants_wizard {
        if args.no_storage || (args.tui && args.no_storage) {
            return Err("--tui cannot be combined with --no-storage".to_string());
        }
        if !tui::run(&mut config)? {
            println!("Bootstrap cancelled.");
            return Ok(());
        }
    }

    if !storage_mode && config.storage.encryption.enabled() {
        return Err(
            "manual-mount mode (--target/--no-storage) cannot create a LUKS container; use --disk for guided storage"
                .to_string(),
        );
    }
    if !storage_mode && !config.dry_run && !args.print_plan && !super::is_mounted(&config.target) {
        return Err(format!(
            "target '{}' is not mounted; mount the root filesystem there first, or pass --disk for guided storage",
            config.target.display()
        ));
    }

    config.validate()?;

    // A resumed dual-boot install must reuse the resolved partition plan from
    // the cache, because the new partitions already exist on the disk.
    let resumed_plan = if storage_mode && config.resume {
        InstallState::load(&InstallState::cache_path(&config.cache))
            .ok()
            .and_then(|state| state.plan)
            .filter(|plan| plan.config.dualboot && plan.config.disk == config.storage.disk)
    } else {
        None
    };
    let plan = if let Some(plan) = resumed_plan {
        plan
    } else if storage_mode {
        storage::build_plan(&config.storage)?
    } else {
        storage::plan_from_mounts(
            &config.storage,
            &config.target.to_string_lossy(),
            config.dry_run,
        )?
    };

    if args.print_plan {
        super::print_plan(&config, &plan, storage_mode);
        return Ok(());
    }

    if storage_mode {
        super::prepare_encryption_with(&config, args.yes)?;
    }

    let result = bootstrap_steps(&config, &plan, spec_dir.as_deref(), args, storage_mode);
    if result.is_err() && !config.dry_run {
        eprintln!("\n{}", ":: Bootstrap failed; cleaning up".red().bold());
        let _ = rootfs::unmount_virtual_filesystems(&config.target, false);
        if storage_mode && args.unmount {
            let _ = storage::unmount(&plan, &config.target.to_string_lossy(), false);
        }
    }
    result
}

fn bootstrap_steps(
    config: &InstallConfig,
    plan: &storage::StoragePlan,
    spec_dir: Option<&Path>,
    args: &Args,
    storage_mode: bool,
) -> Result<(), String> {
    let dry = config.dry_run;
    let target = config.target.to_string_lossy().to_string();
    let firmware = super::disk_firmware(config.storage.firmware);

    let mut journal = if dry {
        None
    } else {
        Some(Journal::open(
            &config.cache.join("install.log"),
            &config.cache.join("install-state.json"),
            &config.storage.disk,
            config.resume,
        )?)
    };

    // ------------------------------------------------------------ preflight
    super::step("Preflight checks")?;
    if storage_mode {
        disk::preflight(firmware, config.storage.root_fs.as_str())?;
        super::preflight_storage(plan)?;
    } else {
        let mut missing = Vec::new();
        for tool in ["tar", "blkid"] {
            if !disk::command_exists(tool) {
                missing.push(tool);
            }
        }
        if !missing.is_empty() {
            return Err(format!("missing host tools: {}", missing.join(", ")));
        }
    }
    println!("   {} host tools are available", "✓".green());
    super::checkpoint(&mut journal, Step::Preflight)?;

    // ------------------------------------------------------------ packages
    // Resolve and download everything *before* the disk is touched, so a
    // network failure cannot leave a wiped machine without a system.
    super::step("Resolving packages")?;
    let (selected, repo_urls) = super::resolve_packages(config)?;
    println!(
        "   {} explicit roots -> {} packages",
        config.package_roots().len(),
        selected.len()
    );

    let archives = download_packages(config, &selected, &repo_urls, args.jobs)?;
    super::checkpoint(&mut journal, Step::Download)?;

    // Persist the resolved plan in the live cache before touching the disk so
    // a resumed dual-boot install knows exactly which partitions it created.
    let state = if dry {
        None
    } else {
        let mut state = InstallState::new(
            config,
            config.target.clone(),
            config.cache.clone(),
            spec_dir.map(Path::to_path_buf),
            storage_mode,
        );
        state.plan = Some(plan.clone());
        state.save(&InstallState::cache_path(&config.cache))?;
        Some(state)
    };

    // ------------------------------------------------------------ storage
    if storage_mode {
        let skip_partition = journal
            .as_ref()
            .map(|journal| journal.is_complete(Step::Partition))
            .unwrap_or(false);
        let skip_format = journal
            .as_ref()
            .map(|journal| journal.is_complete(Step::Format))
            .unwrap_or(false);

        if skip_partition {
            println!("{}", ":: Resume: partition table already created".bold());
        } else {
            super::step("Partitioning")?;
            storage::apply_partitions(plan, dry)?;
            super::checkpoint(&mut journal, Step::Partition)?;
        }

        if skip_format {
            println!("{}", ":: Resume: filesystems already created".bold());
        } else {
            super::step("Formatting")?;
            storage::apply_format(plan, dry)?;
            super::checkpoint(&mut journal, Step::Format)?;
        }

        if !dry && super::is_mounted(&config.target) {
            println!("{}", ":: Resume: target is already mounted".bold());
        } else {
            super::step("Mounting")?;
            if skip_format {
                storage::mount_existing(plan, &target, dry)?;
            } else {
                storage::apply_mount(plan, &target, dry)?;
            }
            super::checkpoint(&mut journal, Step::Mount)?;
        }
    } else {
        println!("{}", ":: Using the already-mounted target".bold());
    }

    rootfs::mount_virtual_filesystems(&config.target, dry)?;

    if !journal
        .as_ref()
        .map(|journal| journal.is_complete(Step::Extract))
        .unwrap_or(false)
    {
        super::step("Installing packages")?;
        super::extract_packages(&archives, config, dry)?;
    } else {
        println!("{}", ":: Resume: packages already installed".bold());
    }

    // ------------------------------------------------------------ fstab
    // The bootstrap stage records the filesystem table so the target can be
    // inspected or mounted even before `cit-chroot` runs. The chroot stage
    // rewrites the same entries during system configuration.
    super::step("Writing fstab")?;
    let (root_uuid, esp_uuid, swap_uuid) = super::disk_uuids(plan, dry)?;
    let root_line = storage::fstab_root(plan, &root_uuid, swap_uuid.as_deref());
    let fstab_text = rootfs::fstab_at(
        &root_line,
        &esp_uuid,
        "vfat",
        if config.storage.dualboot {
            "/boot/efi"
        } else {
            "/boot"
        },
    );
    if dry {
        println!("   write {}/etc/fstab", config.target.display());
    } else {
        let etc = config.target.join("etc");
        std::fs::create_dir_all(&etc)
            .map_err(|e| format!("cannot create {}: {e}", etc.display()))?;
        std::fs::write(etc.join("fstab"), fstab_text)
            .map_err(|e| format!("cannot write {}/etc/fstab: {e}", config.target.display()))?;
    }

    // Always write state, including on a resumed bootstrap where extraction
    // was already complete.
    if dry {
        println!(
            "   write {}",
            InstallState::path_in(&config.target).display()
        );
    } else if let Some(state) = &state {
        state.save_all(&config.target, &config.cache)?;
    }
    super::checkpoint(&mut journal, Step::Extract)?;

    if !dry {
        rootfs::unmount_virtual_filesystems(&config.target, false)?;
    } else {
        rootfs::unmount_virtual_filesystems(&config.target, dry)?;
    }

    if args.unmount {
        super::step("Unmounting target")?;
        storage::unmount(plan, &target, dry)?;
    } else {
        println!(
            "{}",
            format!(
                ":: Bootstrap complete. Next: cit-chroot --target {}",
                config.target.display()
            )
            .green()
            .bold()
        );
    }
    Ok(())
}

fn download_packages(
    config: &InstallConfig,
    packages: &[crate::repo::Package],
    repos: &std::collections::BTreeMap<String, String>,
    jobs: Option<usize>,
) -> Result<Vec<(crate::repo::Package, PathBuf)>, String> {
    if config.dry_run {
        println!("   {}", "dry run: not downloading archives".dimmed());
        return Ok(packages
            .iter()
            .map(|package| {
                (
                    package.clone(),
                    config.cache.join(super::package_filename(package)),
                )
            })
            .collect());
    }

    let options = download::DownloadOptions {
        cache: config.cache.clone(),
        offline: config.offline,
        jobs: jobs.unwrap_or(4).max(1),
        mirrors: config.mirrors.clone(),
        retries: 2,
    };
    download::fetch_all(packages, repos, &options).map_err(|errors| {
        let details: Vec<String> = errors
            .iter()
            .map(|error| format!("{}: {}", error.package, error.message))
            .collect();
        format!(
            "failed to download {} package(s):\n  {}",
            details.len(),
            details.join("\n  ")
        )
    })
}
