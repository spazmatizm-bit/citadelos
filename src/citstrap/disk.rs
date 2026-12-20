//! Disk selection, partitioning and mounting for `citstrap`.
//!
//! Everything is expressed as a command plan first. `execute_plan` either
//! prints the commands (dry run) or runs them, which keeps the destructive
//! part auditable and lets the planner be tested without root.

use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firmware {
    Bios,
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

/// Partition layout for one disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub disk: String,
    pub firmware: Firmware,
    /// EFI system partition (also mounted at `/boot`).
    pub esp: String,
    /// Root partition.
    pub root: String,
}

pub fn detect_firmware() -> Firmware {
    if Path::new("/sys/firmware/efi").is_dir() {
        Firmware::Uefi
    } else {
        Firmware::Bios
    }
}

/// Partition device name for `disk` and 1-based partition number.
pub fn partition_path(disk: &str, number: u32) -> String {
    let needs_p = disk
        .trim_end_matches('/')
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_digit());
    if needs_p {
        format!("{}p{}", disk.trim_end_matches('/'), number)
    } else {
        format!("{}{}", disk.trim_end_matches('/'), number)
    }
}

pub fn layout(disk: &str, firmware: Firmware) -> Layout {
    match firmware {
        // 1 MiB BIOS boot, 512 MiB ESP, rest root.
        Firmware::Bios => Layout {
            disk: disk.to_string(),
            firmware,
            esp: partition_path(disk, 2),
            root: partition_path(disk, 3),
        },
        Firmware::Uefi => Layout {
            disk: disk.to_string(),
            firmware,
            esp: partition_path(disk, 1),
            root: partition_path(disk, 2),
        },
    }
}

fn sgdisk_layout(layout: &Layout) -> Vec<String> {
    let mut args = vec![
        "sgdisk".to_string(),
        "--zap-all".to_string(),
        "--clear".to_string(),
    ];
    match layout.firmware {
        Firmware::Bios => {
            args.extend([
                "--new=1:0:+1M".to_string(),
                "--typecode=1:ef02".to_string(),
                "--change-name=1:BIOS".to_string(),
                "--new=2:0:+512M".to_string(),
                "--typecode=2:ef00".to_string(),
                "--change-name=2:ESP".to_string(),
                "--new=3:0:0".to_string(),
                "--typecode=3:8300".to_string(),
                "--change-name=3:root".to_string(),
            ]);
        }
        Firmware::Uefi => {
            args.extend([
                "--new=1:0:+512M".to_string(),
                "--typecode=1:ef00".to_string(),
                "--change-name=1:ESP".to_string(),
                "--new=2:0:0".to_string(),
                "--typecode=2:8300".to_string(),
                "--change-name=2:root".to_string(),
            ]);
        }
    }
    args.push(layout.disk.clone());
    args
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionTool {
    Sgdisk,
    Parted,
}

fn parted_script(layout: &Layout) -> Vec<Vec<String>> {
    let disk = layout.disk.clone();
    let mut commands: Vec<Vec<&str>> = vec![vec!["mklabel", "gpt"], vec!["unit", "MiB"]];
    match layout.firmware {
        Firmware::Bios => {
            commands.push(vec!["mkpart", "BIOS", "1MiB", "2MiB"]);
            commands.push(vec!["set", "1", "bios_grub", "on"]);
            commands.push(vec!["mkpart", "ESP", "fat32", "2MiB", "514MiB"]);
            commands.push(vec!["set", "2", "esp", "on"]);
            commands.push(vec!["mkpart", "root", "ext4", "514MiB", "100%"]);
        }
        Firmware::Uefi => {
            commands.push(vec!["mkpart", "ESP", "fat32", "1MiB", "513MiB"]);
            commands.push(vec!["set", "1", "esp", "on"]);
            commands.push(vec!["mkpart", "root", "ext4", "513MiB", "100%"]);
        }
    }

    commands
        .into_iter()
        .map(|command| {
            let mut argv = vec!["parted".to_string(), "-s".to_string(), disk.clone()];
            argv.extend(command.into_iter().map(str::to_string));
            argv
        })
        .collect()
}

fn refresh_partition_table(disk: &str) -> Vec<Vec<String>> {
    let mut plan = Vec::new();
    if command_exists("partprobe") {
        plan.push(vec!["partprobe".to_string(), disk.to_string()]);
    } else {
        // `partx -u` updates the kernel's partition table from the disk.
        plan.push(vec![
            "partx".to_string(),
            "-u".to_string(),
            disk.to_string(),
        ]);
    }
    if command_exists("udevadm") {
        plan.push(vec!["udevadm".to_string(), "settle".to_string()]);
    }
    plan
}

/// Commands that create the GPT partition table.
pub fn partition_plan_with(layout: &Layout, tool: PartitionTool) -> Vec<Vec<String>> {
    let mut plan = match tool {
        PartitionTool::Sgdisk => vec![sgdisk_layout(layout)],
        PartitionTool::Parted => parted_script(layout),
    };
    plan.extend(refresh_partition_table(&layout.disk));
    plan
}

/// Pick the best available partitioning tool.
pub fn partition_plan(layout: &Layout) -> Vec<Vec<String>> {
    let tool = if command_exists("sgdisk") {
        PartitionTool::Sgdisk
    } else {
        PartitionTool::Parted
    };
    partition_plan_with(layout, tool)
}

/// Commands that format both partitions.
pub fn format_plan(layout: &Layout, root_fs: &str) -> Result<Vec<Vec<String>>, String> {
    let mkfs = match root_fs {
        "ext4" => vec!["mkfs.ext4", "-F", "-L", "CitadelOS"],
        "btrfs" => vec!["mkfs.btrfs", "-f", "-L", "CitadelOS"],
        "xfs" => vec!["mkfs.xfs", "-f", "-L", "CitadelOS"],
        other => {
            return Err(format!(
                "unsupported root filesystem '{}' (use ext4, btrfs or xfs)",
                other
            ))
        }
    };

    let mut root = mkfs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    root.push(layout.root.clone());

    Ok(vec![
        vec![
            "mkfs.vfat".to_string(),
            "-F32".to_string(),
            "-n".to_string(),
            "CITADEL_ESP".to_string(),
            layout.esp.clone(),
        ],
        root,
    ])
}

/// Commands that mount the new system at `target`.
pub fn mount_plan(layout: &Layout, target: &str) -> Vec<Vec<String>> {
    vec![
        vec!["mount".to_string(), layout.root.clone(), target.to_string()],
        vec![
            "mkdir".to_string(),
            "-p".to_string(),
            format!("{}/boot", target.trim_end_matches('/')),
        ],
        vec![
            "mount".to_string(),
            layout.esp.clone(),
            format!("{}/boot", target.trim_end_matches('/')),
        ],
    ]
}

/// Validate a candidate target disk before anything destructive happens.
pub fn validate_disk(disk: &str) -> Result<(), String> {
    let path = Path::new(disk);
    if !path.is_absolute() {
        return Err(format!("disk path must be absolute: {}", disk));
    }
    let metadata = fs::metadata(path).map_err(|e| format!("cannot access {}: {}", disk, e))?;
    if !metadata.file_type().is_block_device() {
        return Err(format!("{} is not a block device", disk));
    }

    // Check if the disk or any of its partitions are currently mounted
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    for line in mounts.lines() {
        let source = line.split_whitespace().next().unwrap_or("");
        if source == disk {
            return Err(format!(
                "{} is currently mounted. Unmount it or choose a different disk.",
                disk
            ));
        }
        if let Some(suffix) = source.strip_prefix(disk) {
            if (suffix.starts_with('p') || suffix.chars().all(|c| c.is_ascii_digit()))
                && !suffix.is_empty()
            {
                return Err(format!(
                    "{} (partition {}) is currently mounted. Unmount it.",
                    disk, source
                ));
            }
        }
    }

    Ok(())
}

pub fn command_exists(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file()
    })
}

/// Check host tools before the user enters passwords or the disk is touched.
pub fn preflight(firmware: Firmware, root_fs: &str) -> Result<(), String> {
    let mkfs = match root_fs {
        "ext4" => "mkfs.ext4",
        "btrfs" => "mkfs.btrfs",
        "xfs" => "mkfs.xfs",
        other => return Err(format!("unsupported root filesystem '{}'", other)),
    };

    // Only host-side filesystem/disk tools are checked here. GRUB, dracut
    // and mkinitcpio are installed into the target and run through `chroot`
    // later, so requiring them on the live/installer host rejects perfectly
    // valid minimal environments.
    let mut required = vec![
        "mkfs.vfat",
        mkfs,
        "blkid",
        "mount",
        "umount",
        "chroot",
        "tar",
    ];
    if !command_exists("partprobe") && !command_exists("partx") {
        required.push("partprobe or partx");
    }
    if !command_exists("sgdisk") && !command_exists("parted") {
        required.push("sgdisk or parted");
    }
    let _ = firmware;

    let missing: Vec<&str> = required
        .into_iter()
        .filter(|tool| !command_exists(tool))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "missing host tools: {} (install them and retry)",
            missing.join(", ")
        ))
    }
}

/// Run a command plan, or print it when `dry_run` is set.
pub fn execute_plan(plan: &[Vec<String>], dry_run: bool) -> Result<(), String> {
    for command in plan {
        execute(command, dry_run)?;
    }
    Ok(())
}

pub fn execute(command: &[String], dry_run: bool) -> Result<(), String> {
    if command.is_empty() {
        return Ok(());
    }
    let rendered = command.join(" ");
    if dry_run {
        println!("   $ {}", rendered);
        return Ok(());
    }
    let status = Command::new(&command[0])
        .args(&command[1..])
        .status()
        .map_err(|e| format!("failed to run '{}': {}", rendered, e))?;
    if !status.success() {
        return Err(format!("command failed ({}): {}", status, rendered));
    }
    Ok(())
}

pub fn uuid(partition: &str) -> Result<String, String> {
    let output = Command::new("blkid")
        .args(["-s", "UUID", "-o", "value", partition])
        .output()
        .map_err(|e| format!("blkid {}: {}", partition, e))?;
    if !output.status.success() {
        return Err(format!("blkid could not read {}", partition));
    }
    let uuid = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if uuid.is_empty() {
        return Err(format!("no filesystem UUID on {}", partition));
    }
    Ok(uuid)
}

pub fn unmount(target: &str, dry_run: bool) -> Result<(), String> {
    if dry_run {
        println!("   $ umount -R {}", target);
        return Ok(());
    }
    let status = Command::new("umount")
        .args(["-R", target])
        .status()
        .map_err(|e| format!("umount {}: {}", target, e))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("umount -R {} failed", target))
    }
}

/// A block device that can be offered as an installation target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub path: String,
    pub size_bytes: u64,
    pub model: String,
}

pub fn list_disks() -> Vec<DiskInfo> {
    let mut disks = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/block") else {
        return disks;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("zram")
            || name.starts_with("sr")
            || name.starts_with("dm-")
            || name.starts_with("md")
        {
            continue;
        }
        let dir = entry.path();
        let sectors = fs::read_to_string(dir.join("size"))
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let size_bytes = sectors.saturating_mul(512);
        let model = fs::read_to_string(dir.join("device/model"))
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "disk".to_string());
        disks.push(DiskInfo {
            path: format!("/dev/{}", name),
            size_bytes,
            model,
        });
    }
    disks.sort_by(|a, b| a.path.cmp(&b.path));
    disks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_names_follow_device_style() {
        assert_eq!(partition_path("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition_path("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
        assert_eq!(partition_path("/dev/mmcblk0", 3), "/dev/mmcblk0p3");
    }

    #[test]
    fn layouts_match_firmware() {
        let bios = layout("/dev/sda", Firmware::Bios);
        assert_eq!(bios.esp, "/dev/sda2");
        assert_eq!(bios.root, "/dev/sda3");

        let uefi = layout("/dev/nvme0n1", Firmware::Uefi);
        assert_eq!(uefi.esp, "/dev/nvme0n1p1");
        assert_eq!(uefi.root, "/dev/nvme0n1p2");
    }

    #[test]
    fn bios_plan_has_boot_esp_and_root() {
        let plan = partition_plan_with(&layout("/dev/sda", Firmware::Bios), PartitionTool::Sgdisk);
        assert!(plan[0].iter().any(|arg| arg == "--typecode=1:ef02"));
        assert!(plan[0].iter().any(|arg| arg == "--typecode=2:ef00"));
        assert!(plan[0].iter().any(|arg| arg == "--typecode=3:8300"));
        assert_eq!(plan[0].last().unwrap(), "/dev/sda");
    }

    #[test]
    fn parted_plan_marks_the_esp() {
        let plan = partition_plan_with(
            &layout("/dev/nvme0n1", Firmware::Uefi),
            PartitionTool::Parted,
        );
        let rendered = plan
            .iter()
            .map(|command| command.join(" "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("mklabel gpt"));
        assert!(rendered.contains("mkpart ESP fat32 1MiB 513MiB"));
        assert!(rendered.contains("set 1 esp on"));
        assert!(rendered.contains("mkpart root ext4 513MiB 100%"));
    }

    #[test]
    fn formats_supported_filesystems_only() {
        let disk = layout("/dev/sda", Firmware::Uefi);
        assert!(format_plan(&disk, "ext4").is_ok());
        assert!(format_plan(&disk, "btrfs").is_ok());
        assert!(format_plan(&disk, "xfs").is_ok());
        assert!(format_plan(&disk, "ntfs").is_err());
    }

    #[test]
    fn mount_plan_mounts_esp_at_boot() {
        let disk = layout("/dev/sda", Firmware::Uefi);
        let plan = mount_plan(&disk, "/mnt");
        assert_eq!(plan[2], ["mount", "/dev/sda1", "/mnt/boot"]);
    }

    #[test]
    fn preflight_rejects_unknown_filesystems() {
        let error = preflight(Firmware::Uefi, "ntfs").unwrap_err();
        assert!(error.contains("unsupported root filesystem"));
    }

    #[test]
    fn rejects_regular_files_as_disks() {
        let path = std::env::temp_dir().join(format!("citstrap-disk-{}", std::process::id()));
        fs::write(&path, b"not a disk").unwrap();
        let error = validate_disk(&path.to_string_lossy()).unwrap_err();
        assert!(error.contains("not a block device"));
        let _ = fs::remove_file(path);
    }
}
