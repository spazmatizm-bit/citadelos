//! Storage planning for citstrap v2: GPT, LUKS2, LVM, Btrfs subvolumes and
//! swap. The planner is pure; `apply` is the only code that touches a disk.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::disk;
use super::model::{Encryption, Firmware, RootFs, StorageConfig, Swap};

pub const ESP_LABEL: &str = "CITADEL_ESP";
pub const ROOT_LABEL: &str = "CitadelOS";
pub const CRYPT_NAME: &str = "citadel_crypt";
pub const VG_NAME: &str = "citadel";
pub const LV_NAME: &str = "root";

const ESP_GUID: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
const BIOS_BOOT_GUID: &str = "21686148-6449-6E6F-744E-656564454649";
const LINUX_FS_GUID: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";
const LINUX_SWAP_GUID: &str = "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F";
const DUALBOOT_MIN_ROOT_MIB: u64 = 8192;

#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub path: String,
    pub size_bytes: u64,
    pub model: String,
    pub removable: bool,
    pub rotational: bool,
    pub partitions: Vec<String>,
}

impl DiskInfo {
    pub fn size_gib(&self) -> f64 {
        self.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    BiosBoot,
    Esp,
    Swap,
    Root,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Partition {
    pub number: u32,
    pub role: Role,
    pub device: String,
    pub size_mib: Option<u64>,
    pub typecode: String,
    pub name: String,
    /// Starting sector (only recorded for dual-boot partitions created in free space).
    #[serde(default)]
    pub start_sector: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePlan {
    pub config: StorageConfig,
    /// Partitions created by this plan. In dual-boot mode these are only the
    /// new partitions; existing partitions on the disk are never included.
    pub partitions: Vec<Partition>,
    pub esp: String,
    pub root_partition: String,
    pub swap_partition: Option<String>,
    /// `/dev/mapper/citadel_crypt` when encryption is enabled.
    pub crypt_device: Option<String>,
    /// `/dev/mapper/citadel-root` when LVM is enabled.
    pub lvm_device: Option<String>,
    /// Device that receives the root filesystem and is mounted at `/`.
    pub root_device: String,
    /// True when the ESP is being created and must be formatted.
    #[serde(default)]
    pub esp_new: bool,
    /// Logical sector size of the target disk.
    #[serde(default = "default_sector_size")]
    pub sector_size: u64,
}

fn default_sector_size() -> u64 {
    512
}

impl StoragePlan {
    pub fn encrypted(&self) -> bool {
        self.config.encryption.enabled()
    }

    pub fn lvm(&self) -> bool {
        self.config.lvm
    }

    pub fn btrfs_subvolumes(&self) -> bool {
        self.config.btrfs_subvolumes && self.config.root_fs.supports_subvolumes()
    }

    pub fn swap(&self) -> &Swap {
        &self.config.swap
    }

    /// Where the ESP is mounted in the installed system.
    pub fn esp_mount(&self) -> &'static str {
        if self.config.dualboot {
            "/boot/efi"
        } else {
            "/boot"
        }
    }
}

fn next_number(partitions: &[Partition]) -> u32 {
    partitions.iter().map(|p| p.number).max().unwrap_or(0) + 1
}

pub fn build_plan(config: &StorageConfig) -> Result<StoragePlan, String> {
    if config.dualboot {
        let layout = inspect_disk(&config.disk)?;
        return build_dualboot_plan(config, &layout);
    }
    build_wipe_plan(config)
}

fn build_wipe_plan(config: &StorageConfig) -> Result<StoragePlan, String> {
    if config.disk.is_empty() {
        return Err("no target disk selected".to_string());
    }
    let mut partitions = Vec::new();

    if config.firmware == Firmware::Bios {
        let number = next_number(&partitions);
        partitions.push(Partition {
            number,
            role: Role::BiosBoot,
            device: disk::partition_path(&config.disk, number),
            size_mib: Some(config.bios_boot_size_mib.max(1)),
            typecode: "ef02".to_string(),
            name: "BIOS".to_string(),
            start_sector: None,
        });
    }

    let number = next_number(&partitions);
    partitions.push(Partition {
        number,
        role: Role::Esp,
        device: disk::partition_path(&config.disk, number),
        size_mib: Some(config.esp_size_mib.max(256)),
        typecode: "ef00".to_string(),
        name: "ESP".to_string(),
        start_sector: None,
    });

    let mut swap_partition = None;
    if config.swap.needs_partition() {
        let number = next_number(&partitions);
        let device = disk::partition_path(&config.disk, number);
        partitions.push(Partition {
            number,
            role: Role::Swap,
            device: device.clone(),
            size_mib: Some(config.swap.size_mib().max(64)),
            typecode: "8200".to_string(),
            name: "swap".to_string(),
            start_sector: None,
        });
        swap_partition = Some(device);
    }

    let number = next_number(&partitions);
    let root_partition = disk::partition_path(&config.disk, number);
    partitions.push(Partition {
        number,
        role: Role::Root,
        device: root_partition.clone(),
        size_mib: None,
        typecode: "8300".to_string(),
        name: "root".to_string(),
        start_sector: None,
    });

    let esp = partitions
        .iter()
        .find(|p| p.role == Role::Esp)
        .map(|p| p.device.clone())
        .ok_or_else(|| "internal error: no ESP".to_string())?;

    let crypt_device = if config.encryption.enabled() {
        Some(format!("/dev/mapper/{CRYPT_NAME}"))
    } else {
        None
    };

    let lvm_device = if config.lvm {
        Some(format!("/dev/mapper/{VG_NAME}-{LV_NAME}"))
    } else {
        None
    };
    let root_device = lvm_device
        .clone()
        .or_else(|| crypt_device.clone())
        .unwrap_or_else(|| root_partition.clone());

    Ok(StoragePlan {
        config: config.clone(),
        partitions,
        esp,
        root_partition,
        swap_partition,
        crypt_device,
        lvm_device,
        root_device,
        esp_new: true,
        sector_size: 512,
    })
}

/// Geometry and existing partitions of a target disk, as reported by sfdisk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLayout {
    pub path: String,
    pub label: String,
    pub sector_size: u64,
    pub first_usable: u64,
    pub last_usable: u64,
    pub partitions: Vec<PartitionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionInfo {
    pub number: u32,
    pub device: String,
    pub start: u64,
    pub size: u64,
    pub type_id: String,
    pub name: Option<String>,
    pub fstype: Option<String>,
}

impl DiskLayout {
    pub fn is_gpt(&self) -> bool {
        self.label.eq_ignore_ascii_case("gpt")
    }
}

fn align_sectors(sector_size: u64) -> u64 {
    (1024 * 1024 / sector_size.max(1)).max(1)
}

fn align_up(value: u64, alignment: u64) -> u64 {
    if alignment <= 1 {
        return value;
    }
    value.div_ceil(alignment) * alignment
}

fn disk_total_bytes(disk: &str) -> Result<u64, String> {
    if let Some(name) = Path::new(disk).file_name().and_then(|n| n.to_str()) {
        if let Ok(text) = fs::read_to_string(format!("/sys/class/block/{name}/size")) {
            if let Ok(sectors) = text.trim().parse::<u64>() {
                return Ok(sectors.saturating_mul(512));
            }
        }
    }
    if let Ok(metadata) = fs::metadata(disk) {
        if metadata.len() > 0 {
            return Ok(metadata.len());
        }
    }
    let output = Command::new("blockdev")
        .args(["--getsize64", disk])
        .output()
        .map_err(|e| format!("cannot determine size of {disk}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot determine size of {disk}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("cannot parse size of {disk}"))
}

fn probe_fstype(device: &str) -> Option<String> {
    if !disk::command_exists("blkid") {
        return None;
    }
    let output = Command::new("blkid")
        .args(["-p", "-s", "TYPE", "-o", "value", device])
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Parse an `sfdisk --json` dump into a [`DiskLayout`].
pub fn parse_sfdisk_layout(
    disk: &str,
    json_text: &str,
    total_bytes: u64,
) -> Result<DiskLayout, String> {
    let value: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| format!("invalid sfdisk JSON: {e}"))?;
    let table = value
        .get("partitiontable")
        .ok_or_else(|| format!("{disk} has no partition table"))?;
    let label = table
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if label.is_empty() {
        return Err(format!("{disk} has no partition table"));
    }
    let sector_size = table
        .get("sectorsize")
        .and_then(|v| v.as_u64())
        .unwrap_or(512);
    let total_sectors = total_bytes / sector_size;
    let align = align_sectors(sector_size);
    let first_usable = table
        .get("firstlba")
        .and_then(|v| v.as_u64())
        .unwrap_or(align);
    let last_usable = table
        .get("lastlba")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| total_sectors.saturating_sub(1));

    let mut partitions = Vec::new();
    if let Some(items) = table.get("partitions").and_then(|v| v.as_array()) {
        for item in items {
            let node = item
                .get("node")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let number = node
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
                .parse::<u32>()
                .ok()
                .ok_or_else(|| format!("cannot parse partition number from '{node}'"))?;
            let start = item
                .get("start")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| format!("partition {node} has no start sector"))?;
            let size = item
                .get("size")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| format!("partition {node} has no size"))?;
            let type_id = item
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let type_id = if label.eq_ignore_ascii_case("gpt") {
                type_id.to_ascii_uppercase()
            } else {
                type_id.to_ascii_lowercase()
            };
            let device = disk::partition_path(disk, number);
            let fstype = probe_fstype(&device);
            partitions.push(PartitionInfo {
                number,
                device,
                start,
                size,
                type_id,
                name: item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                fstype,
            });
        }
    }
    partitions.sort_by_key(|p| p.start);
    Ok(DiskLayout {
        path: disk.to_string(),
        label,
        sector_size,
        first_usable,
        last_usable,
        partitions,
    })
}

/// Inspect an existing disk without changing it.
pub fn inspect_disk(disk: &str) -> Result<DiskLayout, String> {
    if disk.is_empty() {
        return Err("no target disk selected".to_string());
    }
    let output = Command::new("sfdisk")
        .args(["--json", disk])
        .output()
        .map_err(|e| format!("failed to run sfdisk on {disk}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(if stderr.is_empty() {
            format!("{disk} does not contain a readable partition table")
        } else {
            format!("cannot inspect {disk}: {stderr}")
        });
    }
    let total_bytes = disk_total_bytes(disk)?;
    let text = String::from_utf8_lossy(&output.stdout);
    parse_sfdisk_layout(disk, &text, total_bytes)
}

fn is_esp_partition(info: &PartitionInfo) -> bool {
    if info.type_id.eq_ignore_ascii_case(ESP_GUID) {
        return true;
    }
    let mbr_esp = info.type_id.eq_ignore_ascii_case("c") || info.type_id.eq_ignore_ascii_case("ef");
    mbr_esp
        && info
            .fstype
            .as_deref()
            .is_some_and(|fstype| fstype.eq_ignore_ascii_case("vfat"))
}

fn is_bios_boot_partition(info: &PartitionInfo) -> bool {
    info.type_id.eq_ignore_ascii_case(BIOS_BOOT_GUID)
}

/// Unallocated regions as (first aligned sector, whole MiB available).
fn free_regions(layout: &DiskLayout) -> Vec<(u64, u64)> {
    let align = align_sectors(layout.sector_size);
    let mut partitions: Vec<&PartitionInfo> = layout.partitions.iter().collect();
    partitions.sort_by_key(|p| p.start);
    let mut regions = Vec::new();
    let mut cursor = layout.first_usable;
    for partition in partitions {
        if partition.start > cursor {
            let start = align_up(cursor, align);
            let end = partition.start.saturating_sub(1);
            if start <= end {
                let mib = (end - start + 1) / align;
                if mib > 0 {
                    regions.push((start, mib));
                }
            }
        }
        let end = partition.start.saturating_add(partition.size);
        if end > cursor {
            cursor = end;
        }
    }
    if cursor <= layout.last_usable {
        let start = align_up(cursor, align);
        let end = layout.last_usable;
        if start <= end {
            let mib = (end - start + 1) / align;
            if mib > 0 {
                regions.push((start, mib));
            }
        }
    }
    regions
}

fn usable_numbers(layout: &DiskLayout) -> Result<Vec<u32>, String> {
    let existing: std::collections::HashSet<u32> =
        layout.partitions.iter().map(|p| p.number).collect();
    if layout.is_gpt() {
        return Ok((1..=128)
            .filter(|number| !existing.contains(number))
            .collect());
    }
    // MBR: only primary slots 1-4 are supported; extended/logical layouts are
    // left untouched. Refuse if an extended partition already exists.
    for partition in &layout.partitions {
        if partition.number > 4 || matches!(partition.type_id.as_str(), "5" | "f" | "85" | "0f") {
            return Err(format!(
                "{} uses extended/logical MBR partitions; dual-boot mode needs a GPT disk or an MBR disk with only primary partitions",
                layout.path
            ));
        }
    }
    Ok((1..=4)
        .filter(|number| !existing.contains(number))
        .collect())
}

#[derive(Debug, Clone)]
struct NewPartitionSpec {
    role: Role,
    size_mib: Option<u64>,
    typecode: String,
    name: String,
}

/// Build a non-destructive plan for installing alongside an existing OS.
pub fn build_dualboot_plan(
    config: &StorageConfig,
    layout: &DiskLayout,
) -> Result<StoragePlan, String> {
    if config.disk.is_empty() {
        return Err("no target disk selected".to_string());
    }
    if layout.path != config.disk {
        return Err(format!(
            "layout is for {}, not {}",
            layout.path, config.disk
        ));
    }
    if !layout.is_gpt() && !layout.label.eq_ignore_ascii_case("dos") {
        return Err(format!(
            "unsupported partition table '{}' on {} (GPT or MBR is required)",
            layout.label, config.disk
        ));
    }
    if config.firmware == Firmware::Uefi && !layout.is_gpt() {
        return Err(format!(
            "{} uses MBR/DOS partitioning; dual-boot UEFI installs need a GPT disk (choose BIOS firmware for an MBR disk)",
            config.disk
        ));
    }
    if config.encryption.enabled() || config.lvm {
        return Err(
            "dual-boot installs do not support LUKS2 or LVM yet (GRUB must read /boot without unlocking the root)"
                .to_string(),
        );
    }

    // ------------------------------------------------------------ ESP
    let mut esp_device = String::new();
    let mut esp_new = false;
    let mut new_esp_mib = 0u64;
    if config.firmware == Firmware::Uefi {
        if let Some(explicit) = &config.esp_partition {
            let partition = layout
                .partitions
                .iter()
                .find(|p| &p.device == explicit)
                .ok_or_else(|| {
                    format!(
                        "ESP partition '{explicit}' was not found on {}",
                        config.disk
                    )
                })?;
            if !is_esp_partition(partition) {
                return Err(format!(
                    "'{explicit}' is not an EFI System Partition (use an existing FAT32 ESP or omit --esp)"
                ));
            }
            esp_device = explicit.clone();
        } else if let Some(partition) = layout.partitions.iter().find(|p| is_esp_partition(p)) {
            esp_device = partition.device.clone();
        } else {
            esp_new = true;
            new_esp_mib = config.esp_size_mib.max(256);
        }
    }

    // ------------------------------------------------------- BIOS boot
    let mut bios_new = false;
    let mut new_bios_mib = 0u64;
    if config.firmware == Firmware::Bios
        && layout.is_gpt()
        && !layout.partitions.iter().any(is_bios_boot_partition)
    {
        bios_new = true;
        new_bios_mib = config.bios_boot_size_mib.max(1);
    }

    // ------------------------------------------------------------ root
    let mut root_partition = String::new();
    let mut root_new = false;
    if let Some(existing) = &config.reuse_root_partition {
        let partition = layout
            .partitions
            .iter()
            .find(|p| &p.device == existing)
            .ok_or_else(|| {
                format!(
                    "root partition '{existing}' was not found on {}",
                    config.disk
                )
            })?;
        if is_esp_partition(partition) || is_bios_boot_partition(partition) {
            return Err(format!(
                "'{existing}' is a boot partition, not a root partition"
            ));
        }
        if Some(existing) == config.esp_partition.as_ref() {
            return Err("the ESP cannot also be used as the root partition".to_string());
        }
        root_partition = existing.clone();
    } else {
        root_new = true;
    }

    // ------------------------------------------------------------ swap
    let swap_new = config.swap.needs_partition();
    let new_swap_mib = if swap_new {
        config.swap.size_mib().max(64)
    } else {
        0
    };

    let gpt = layout.is_gpt();
    let (esp_type, bios_type, swap_type, root_type) = if gpt {
        (
            ESP_GUID.to_string(),
            BIOS_BOOT_GUID.to_string(),
            LINUX_SWAP_GUID.to_string(),
            LINUX_FS_GUID.to_string(),
        )
    } else {
        (
            "c".to_string(),
            "0".to_string(),
            "82".to_string(),
            "83".to_string(),
        )
    };

    let root_size_explicit = if root_new { config.root_size_mib } else { None };
    let mut specs: Vec<NewPartitionSpec> = Vec::new();
    if bios_new {
        specs.push(NewPartitionSpec {
            role: Role::BiosBoot,
            size_mib: Some(new_bios_mib),
            typecode: bios_type,
            name: "BIOS".to_string(),
        });
    }
    if esp_new {
        specs.push(NewPartitionSpec {
            role: Role::Esp,
            size_mib: Some(new_esp_mib),
            typecode: esp_type,
            name: "CitadelOS ESP".to_string(),
        });
    }
    if swap_new {
        specs.push(NewPartitionSpec {
            role: Role::Swap,
            size_mib: Some(new_swap_mib),
            typecode: swap_type,
            name: "CitadelOS swap".to_string(),
        });
    }
    if root_new {
        specs.push(NewPartitionSpec {
            role: Role::Root,
            size_mib: root_size_explicit,
            typecode: root_type,
            name: "CitadelOS root".to_string(),
        });
    }

    // Allocate new partitions from unallocated space.
    if !specs.is_empty() {
        let fixed_mib: u64 = specs
            .iter()
            .filter_map(|spec| spec.size_mib)
            .map(|size| size.max(1))
            .sum();
        let root_dynamic = root_new && root_size_explicit.is_none();
        let regions = free_regions(layout);
        let mut selected: Option<(u64, u64, u64)> = None; // (start, region_mib, root_mib)
        for (start, mib) in &regions {
            if root_dynamic {
                if *mib > fixed_mib {
                    let root_mib = *mib - fixed_mib;
                    if root_mib >= DUALBOOT_MIN_ROOT_MIB {
                        let better = selected
                            .as_ref()
                            .map(|(_, _, best_root)| root_mib > *best_root)
                            .unwrap_or(true);
                        if better {
                            selected = Some((*start, *mib, root_mib));
                        }
                    }
                }
            } else {
                let needed = fixed_mib.max(1);
                if *mib >= needed {
                    let better = selected
                        .as_ref()
                        .map(|(_, best_mib, _)| *mib > *best_mib)
                        .unwrap_or(true);
                    if better {
                        selected = Some((*start, *mib, 0));
                    }
                }
            }
        }
        let Some((region_start, _region_mib, dynamic_root_mib)) = selected else {
            let largest = regions.iter().map(|(_, size)| *size).max().unwrap_or(0);
            if root_dynamic {
                return Err(format!(
                    "not enough unallocated space on {}: need at least {} MiB for the new partitions and a {DUALBOOT_MIN_ROOT_MIB} MiB root (largest free region is {largest} MiB)",
                    config.disk,
                    fixed_mib + DUALBOOT_MIN_ROOT_MIB
                ));
            }
            let needed = fixed_mib.max(1);
            return Err(format!(
                "not enough unallocated space on {}: need {needed} MiB for the new partitions (largest free region is {largest} MiB)",
                config.disk
            ));
        };

        let available_numbers = usable_numbers(layout)?;
        if available_numbers.len() < specs.len() {
            return Err(format!(
                "not enough free partition slots on {} for {} new partition(s)",
                config.disk,
                specs.len()
            ));
        }
        let align = align_sectors(layout.sector_size);
        let mut cursor = region_start;
        let mut partitions = Vec::new();
        for (index, spec) in specs.iter().enumerate() {
            let size_mib = match spec.size_mib {
                Some(size) => size.max(1),
                None if spec.role == Role::Root => dynamic_root_mib,
                None => {
                    return Err(format!(
                        "internal error: partition {:?} has no size",
                        spec.role
                    ))
                }
            };
            if cursor.checked_add(size_mib.saturating_mul(align)).is_none() {
                return Err("partition size overflow".to_string());
            }
            let number = available_numbers[index];
            let partition = Partition {
                number,
                role: spec.role,
                device: disk::partition_path(&config.disk, number),
                size_mib: Some(size_mib),
                typecode: spec.typecode.clone(),
                name: spec.name.clone(),
                start_sector: Some(cursor),
            };
            match partition.role {
                Role::Esp => esp_device = partition.device.clone(),
                Role::Swap => {}
                Role::Root => root_partition = partition.device.clone(),
                Role::BiosBoot => {}
            }
            cursor += size_mib * align;
            partitions.push(partition);
        }
        let swap_partition = partitions
            .iter()
            .find(|p| p.role == Role::Swap)
            .map(|p| p.device.clone());
        let crypt_device = if config.encryption.enabled() {
            Some(format!("/dev/mapper/{CRYPT_NAME}"))
        } else {
            None
        };
        let lvm_device = if config.lvm {
            Some(format!("/dev/mapper/{VG_NAME}-{LV_NAME}"))
        } else {
            None
        };
        let root_device = lvm_device
            .clone()
            .or_else(|| crypt_device.clone())
            .unwrap_or_else(|| root_partition.clone());
        return Ok(StoragePlan {
            config: config.clone(),
            partitions,
            esp: esp_device,
            root_partition,
            swap_partition,
            crypt_device,
            lvm_device,
            root_device,
            esp_new,
            sector_size: layout.sector_size,
        });
    }

    let crypt_device = if config.encryption.enabled() {
        Some(format!("/dev/mapper/{CRYPT_NAME}"))
    } else {
        None
    };
    let lvm_device = if config.lvm {
        Some(format!("/dev/mapper/{VG_NAME}-{LV_NAME}"))
    } else {
        None
    };
    let root_device = lvm_device
        .clone()
        .or_else(|| crypt_device.clone())
        .unwrap_or_else(|| root_partition.clone());
    Ok(StoragePlan {
        config: config.clone(),
        partitions: Vec::new(),
        esp: esp_device,
        root_partition,
        swap_partition: None,
        crypt_device,
        lvm_device,
        root_device,
        esp_new,
        sector_size: layout.sector_size,
    })
}

/// sfdisk script used to append new dual-boot partitions in free space.
pub fn dualboot_partition_script(plan: &StoragePlan) -> String {
    let align = align_sectors(plan.sector_size);
    let mut lines = Vec::new();
    for partition in &plan.partitions {
        let Some(start) = partition.start_sector else {
            continue;
        };
        let size_mib = partition.size_mib.unwrap_or(0);
        let size_sectors = size_mib.saturating_mul(align);
        lines.push(format!(
            "start={start}, size={size_sectors}, type={}, name=\"{}\"",
            partition.typecode, partition.name
        ));
    }
    lines.join("\n")
}

fn refresh_partition_commands(disk: &str) -> CommandPlan {
    let mut commands = Vec::new();
    if disk::command_exists("partprobe") {
        commands.push(vec!["partprobe".to_string(), disk.to_string()]);
    } else {
        commands.push(vec![
            "partx".to_string(),
            "-u".to_string(),
            disk.to_string(),
        ]);
    }
    if disk::command_exists("udevadm") {
        commands.push(vec!["udevadm".to_string(), "settle".to_string()]);
    }
    commands
}

/// Commands for dual-boot partitioning. The first entry is the sfdisk command
/// whose script is provided by [`dualboot_partition_script`]; the rest refresh
/// the kernel partition table.
pub fn dualboot_partition_commands(plan: &StoragePlan) -> CommandPlan {
    if plan.partitions.is_empty() {
        return Vec::new();
    }
    let mut commands = vec![vec![
        "sfdisk".to_string(),
        "--append".to_string(),
        plan.config.disk.clone(),
    ]];
    commands.extend(refresh_partition_commands(&plan.config.disk));
    commands
}

fn execute_sfdisk_append(disk: &str, script: &str) -> Result<(), String> {
    use std::io::Write;
    let mut child = Command::new("sfdisk")
        .args(["--append", disk])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run sfdisk on {disk}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .map_err(|e| format!("failed to send partition script to sfdisk: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed to wait for sfdisk: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "sfdisk failed on {disk}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// One command in a destructive plan.
pub type CommandPlan = Vec<Vec<String>>;

fn partition_commands_sgdisk(plan: &StoragePlan) -> CommandPlan {
    let mut args = vec![
        "sgdisk".to_string(),
        "--zap-all".to_string(),
        "--clear".to_string(),
    ];
    for partition in &plan.partitions {
        let new = match partition.size_mib {
            Some(size) => format!("--new={}:0:+{}M", partition.number, size),
            None => format!("--new={}:0:0", partition.number),
        };
        args.push(new);
        args.push(format!(
            "--typecode={}:{}",
            partition.number, partition.typecode
        ));
        args.push(format!(
            "--change-name={}:{}",
            partition.number, partition.name
        ));
    }
    args.push(plan.config.disk.clone());
    vec![args]
}

fn partition_commands_parted(plan: &StoragePlan) -> CommandPlan {
    let disk = plan.config.disk.clone();
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut push = |argv: &[&str]| {
        let mut command = vec!["parted".to_string(), "-s".to_string(), disk.clone()];
        command.extend(argv.iter().map(|s| s.to_string()));
        commands.push(command);
    };
    push(&["mklabel", "gpt"]);
    push(&["unit", "MiB"]);

    let mut cursor = 1u64;
    for partition in &plan.partitions {
        let start = cursor;
        let end = match partition.size_mib {
            Some(size) => {
                cursor += size;
                format!("{}MiB", cursor)
            }
            None => {
                cursor = 0;
                "100%".to_string()
            }
        };
        let start = format!("{}MiB", start);
        let kind = match partition.role {
            Role::Esp => "fat32",
            Role::Swap => "linux-swap",
            Role::Root => plan.config.root_fs.as_str(),
            Role::BiosBoot => "ext4",
        };
        push(&["mkpart", &partition.name, kind, &start, &end]);
        let flag = match partition.role {
            Role::BiosBoot => Some("bios_grub"),
            Role::Esp => Some("esp"),
            _ => None,
        };
        if let Some(flag) = flag {
            let number = partition.number.to_string();
            push(&["set", &number, flag, "on"]);
        }
        if cursor == 0 {
            break;
        }
    }
    commands
}

pub fn partition_commands(plan: &StoragePlan) -> CommandPlan {
    let mut commands = if disk::command_exists("sgdisk") {
        partition_commands_sgdisk(plan)
    } else {
        partition_commands_parted(plan)
    };
    if disk::command_exists("partprobe") {
        commands.push(vec!["partprobe".to_string(), plan.config.disk.clone()]);
    } else {
        commands.push(vec![
            "partx".to_string(),
            "-u".to_string(),
            plan.config.disk.clone(),
        ]);
    }
    if disk::command_exists("udevadm") {
        commands.push(vec!["udevadm".to_string(), "settle".to_string()]);
    }
    commands
}

fn crypt_key_args(encryption: &Encryption) -> Vec<String> {
    match encryption {
        Encryption::Luks2 {
            key_file: Some(path),
        } => vec!["--key-file".to_string(), path.to_string_lossy().to_string()],
        _ => Vec::new(),
    }
}

/// Commands that create LUKS/LVM containers and filesystems.
pub fn format_commands(plan: &StoragePlan) -> CommandPlan {
    let mut commands = Vec::new();
    if plan.esp_new && !plan.esp.is_empty() {
        commands.push(vec![
            "mkfs.vfat".to_string(),
            "-F32".to_string(),
            "-n".to_string(),
            ESP_LABEL.to_string(),
            plan.esp.clone(),
        ]);
    }

    if let Some(swap) = &plan.swap_partition {
        commands.push(vec!["mkswap".to_string(), swap.clone()]);
    }

    let mut pv = plan.root_partition.clone();
    if let Some(crypt) = &plan.crypt_device {
        let mut command = vec![
            "cryptsetup".to_string(),
            "luksFormat".to_string(),
            "--type".to_string(),
            "luks2".to_string(),
            "--batch-mode".to_string(),
        ];
        command.extend(crypt_key_args(&plan.config.encryption));
        command.push(plan.root_partition.clone());
        commands.push(command);

        let mut open = vec![
            "cryptsetup".to_string(),
            "open".to_string(),
            "--type".to_string(),
            "luks2".to_string(),
        ];
        open.extend(crypt_key_args(&plan.config.encryption));
        open.push(plan.root_partition.clone());
        open.push(CRYPT_NAME.to_string());
        commands.push(open);
        pv = crypt.clone();
    }

    if plan.config.lvm {
        commands.push(vec!["pvcreate".to_string(), "-f".to_string(), pv.clone()]);
        commands.push(vec!["vgcreate".to_string(), VG_NAME.to_string(), pv]);
        commands.push(vec![
            "lvcreate".to_string(),
            "-l".to_string(),
            "100%FREE".to_string(),
            "-n".to_string(),
            LV_NAME.to_string(),
            VG_NAME.to_string(),
        ]);
    }

    let mkfs = plan.config.root_fs.mkfs_tool();
    let mut format = vec![mkfs.to_string()];
    match plan.config.root_fs {
        RootFs::Ext4 => {
            format.push("-F".to_string());
            format.push("-L".to_string());
            format.push(ROOT_LABEL.to_string());
        }
        RootFs::Btrfs | RootFs::Xfs => {
            format.push("-f".to_string());
            format.push("-L".to_string());
            format.push(ROOT_LABEL.to_string());
        }
    }
    format.push(plan.root_device.clone());
    commands.push(format);
    commands
}

pub fn mount_commands(plan: &StoragePlan, target: &str) -> CommandPlan {
    let target = target.trim_end_matches('/');
    let mut commands = Vec::new();
    let mut root_options: Vec<String> = plan.config.mount_options.clone();
    if plan.btrfs_subvolumes() {
        root_options.push("subvol=@".to_string());
    }
    if root_options.is_empty() {
        commands.push(vec![
            "mount".to_string(),
            plan.root_device.clone(),
            target.to_string(),
        ]);
    } else {
        commands.push(vec![
            "mount".to_string(),
            "-o".to_string(),
            root_options.join(","),
            plan.root_device.clone(),
            target.to_string(),
        ]);
    }

    if plan.btrfs_subvolumes() {
        for (subvolume, mountpoint) in [
            ("@home", "home"),
            ("@log", "var/log"),
            ("@snapshots", ".snapshots"),
        ] {
            let dir = format!("{target}/{mountpoint}");
            commands.push(vec!["mkdir".to_string(), "-p".to_string(), dir.clone()]);
            commands.push(vec![
                "mount".to_string(),
                "-o".to_string(),
                format!("subvol={subvolume}"),
                plan.root_device.clone(),
                dir,
            ]);
        }
    }

    if !plan.esp.is_empty() {
        if plan.config.dualboot {
            let dir = format!("{target}/boot/efi");
            commands.push(vec!["mkdir".to_string(), "-p".to_string(), dir.clone()]);
            commands.push(vec!["mount".to_string(), plan.esp.clone(), dir]);
        } else {
            commands.push(vec![
                "mkdir".to_string(),
                "-p".to_string(),
                format!("{target}/boot"),
            ]);
            commands.push(vec![
                "mount".to_string(),
                plan.esp.clone(),
                format!("{target}/boot"),
            ]);
        }
    } else if plan.config.dualboot {
        commands.push(vec![
            "mkdir".to_string(),
            "-p".to_string(),
            format!("{target}/boot"),
        ]);
    }

    if let Some(swap) = &plan.swap_partition {
        commands.push(vec!["swapon".to_string(), swap.clone()]);
    }
    commands
}

pub fn unmount_commands(plan: &StoragePlan, target: &str) -> CommandPlan {
    let target = target.trim_end_matches('/');
    let mut commands = Vec::new();
    match &plan.config.swap {
        Swap::Partition { .. } => {
            if let Some(swap) = &plan.swap_partition {
                commands.push(vec!["swapoff".to_string(), swap.clone()]);
            }
        }
        Swap::File { .. } => {
            commands.push(vec!["swapoff".to_string(), format!("{target}/swapfile")]);
        }
        _ => {}
    }
    commands.push(vec![
        "umount".to_string(),
        "-R".to_string(),
        target.to_string(),
    ]);
    if plan.config.lvm {
        commands.push(vec![
            "vgchange".to_string(),
            "-an".to_string(),
            VG_NAME.to_string(),
        ]);
    }
    if plan.crypt_device.is_some() {
        commands.push(vec![
            "cryptsetup".to_string(),
            "close".to_string(),
            CRYPT_NAME.to_string(),
        ]);
    }
    commands
}

/// Commands that create Btrfs subvolumes before the real mount. They mount the
/// new filesystem temporarily and must run between `format` and `mount`.
pub fn btrfs_subvolume_commands(plan: &StoragePlan, target: &str) -> CommandPlan {
    if !plan.btrfs_subvolumes() {
        return Vec::new();
    }
    let scratch = format!("{}/.citstrap-btrfs", target.trim_end_matches('/'));
    let mut commands = vec![
        vec!["mkdir".to_string(), "-p".to_string(), scratch.clone()],
        vec![
            "mount".to_string(),
            plan.root_device.clone(),
            scratch.clone(),
        ],
    ];
    for (subvolume, _) in [
        ("@", "root"),
        ("@home", "home"),
        ("@log", "log"),
        ("@snapshots", "snapshots"),
    ] {
        commands.push(vec![
            "btrfs".to_string(),
            "subvolume".to_string(),
            "create".to_string(),
            format!("{scratch}/{subvolume}"),
        ]);
    }
    commands.push(vec![
        "umount".to_string(),
        "-R".to_string(),
        scratch.clone(),
    ]);
    commands.push(vec!["rmdir".to_string(), scratch]);
    commands
}

/// Discover whole block devices suitable for installation.
pub fn discover_disks() -> Vec<DiskInfo> {
    let mut disks = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/block") else {
        return disks;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("zram")
            || name.starts_with("dm-")
            || name.starts_with("sr")
        {
            continue;
        }
        let base = entry.path();
        if base.join("partition").exists() {
            continue;
        }
        let size_sectors = read_u64(&base.join("size")).unwrap_or(0);
        if size_sectors == 0 {
            continue;
        }
        let model = read_trimmed(&base.join("device/model")).unwrap_or_else(|| name.clone());
        let removable = read_u64(&base.join("removable")).unwrap_or(0) == 1;
        let rotational = read_u64(&base.join("queue/rotational")).unwrap_or(1) == 1;
        let mut partitions = Vec::new();
        if let Ok(children) = fs::read_dir(&base) {
            for child in children.flatten() {
                let child_name = child.file_name().to_string_lossy().to_string();
                if child.path().join("partition").exists() {
                    partitions.push(format!("/dev/{child_name}"));
                }
            }
        }
        partitions.sort();
        disks.push(DiskInfo {
            path: format!("/dev/{name}"),
            size_bytes: size_sectors.saturating_mul(512),
            model,
            removable,
            rotational,
            partitions,
        });
    }
    disks.sort_by(|a, b| a.path.cmp(&b.path));
    disks
}

fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_trimmed(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn mounted_sources() -> Vec<String> {
    fs::read_to_string("/proc/mounts")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_whitespace().next().map(str::to_string))
        .collect()
}

fn disk_and_partitions(disk: &str) -> Vec<String> {
    let mut devices = vec![disk.to_string()];
    let name = Path::new(disk)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        return devices;
    }
    // Members of a disk are exposed *inside* `/sys/block/<disk>/<member>`,
    // not as top-level `/sys/block` entries; identify them by the `partition`
    // attribute (for example `/sys/block/vdb/vdb1/partition`).
    if let Ok(entries) = fs::read_dir(Path::new("/sys/block").join(&name)) {
        for entry in entries.flatten() {
            if entry.path().join("partition").exists() {
                let partition = entry.file_name().to_string_lossy().to_string();
                devices.push(format!("/dev/{partition}"));
            }
        }
    }
    devices
}

/// Reject mounted disks, the disk that hosts `/`, and tiny/removable targets.
pub fn validate_target(plan: &StoragePlan) -> Result<(), String> {
    validate_disk_available(&plan.config.disk, plan.config.allow_removable, "erase")
}

fn validate_disk_available(disk: &str, allow_removable: bool, action: &str) -> Result<(), String> {
    let disk_path = Path::new(disk);
    if !disk_path.is_absolute() {
        return Err(format!("disk path must be absolute (got '{disk}')"));
    }
    let metadata = fs::metadata(disk_path).map_err(|e| format!("cannot access {disk}: {e}"))?;
    use std::os::unix::fs::FileTypeExt;
    if !metadata.file_type().is_block_device() {
        return Err(format!("{disk} is not a block device"));
    }

    let sources = mounted_sources();
    for device in disk_and_partitions(disk) {
        if sources.iter().any(|source| source == &device) {
            return Err(format!(
                "{device} is currently mounted; unmount it or choose another disk"
            ));
        }
    }

    // Refuse the disk that contains the running root filesystem.
    let root_source = fs::read_link("/")
        .ok()
        .and_then(|_| {
            fs::read_to_string("/proc/mounts").ok().and_then(|mounts| {
                mounts
                    .lines()
                    .find(|line| line.split_whitespace().nth(1) == Some("/"))
                    .and_then(|line| line.split_whitespace().next().map(str::to_string))
            })
        })
        .unwrap_or_default();
    if !root_source.is_empty() {
        let root_disk = parent_disk(&root_source);
        if root_disk == disk {
            return Err(format!(
                "{disk} holds the running system; refusing to {action} it"
            ));
        }
    }

    let info = discover_disks().into_iter().find(|info| info.path == disk);
    if let Some(info) = info {
        if info.removable && !allow_removable {
            return Err(format!(
                "{disk} is removable; pass --allow-removable to use it"
            ));
        }
        if info.size_bytes < 8 * 1024 * 1024 * 1024 {
            return Err(format!(
                "{disk} is only {:.1} GiB; at least 8 GiB is required",
                info.size_gib()
            ));
        }
    }
    Ok(())
}

/// Safety checks before adding partitions alongside an existing OS.
pub fn validate_dualboot_target(plan: &StoragePlan) -> Result<(), String> {
    validate_disk_available(&plan.config.disk, plan.config.allow_removable, "modify")?;
    let disk_devices = disk_and_partitions(&plan.config.disk);
    let new_devices: std::collections::HashSet<&str> =
        plan.partitions.iter().map(|p| p.device.as_str()).collect();
    for partition in &plan.partitions {
        if Path::new(&partition.device).exists() {
            return Err(format!(
                "{} already exists; the partition table changed since the plan was built",
                partition.device
            ));
        }
    }
    if !plan.esp_new
        && !plan.esp.is_empty()
        && (!disk_devices.iter().any(|device| device == &plan.esp)
            || !Path::new(&plan.esp).exists())
    {
        return Err(format!(
            "existing ESP '{}' is no longer present on {}",
            plan.esp, plan.config.disk
        ));
    }
    if !new_devices.contains(plan.root_partition.as_str())
        && (!disk_devices
            .iter()
            .any(|device| device == &plan.root_partition)
            || !Path::new(&plan.root_partition).exists())
    {
        return Err(format!(
            "root partition '{}' is no longer present on {}",
            plan.root_partition, plan.config.disk
        ));
    }
    Ok(())
}

fn parent_disk(device: &str) -> String {
    let name = device.trim_start_matches("/dev/");
    if name.starts_with("nvme") || name.starts_with("mmcblk") {
        if let Some(index) = name.find('p') {
            return format!("/dev/{}", &name[..index]);
        }
    }
    let trimmed: String = name.chars().take_while(|c| !c.is_ascii_digit()).collect();
    format!("/dev/{trimmed}")
}

fn luks_passphrase() -> Option<String> {
    std::env::var("CITSTRAP_LUKS_PASSPHRASE")
        .ok()
        .filter(|p| !p.is_empty())
}

/// Run cryptsetup, feeding the passphrase from the environment when no keyfile
/// was configured. Keeps the passphrase out of argv and logs.
fn execute_cryptsetup(command: &[String], dry_run: bool) -> Result<(), String> {
    if dry_run {
        println!("   $ {}", redact(command).join(" "));
        return Ok(());
    }
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("failed to run {}: {}", command[0], e))?;
    if let Some(passphrase) = luks_passphrase() {
        use std::io::Write;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "{passphrase}");
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("failed to wait for cryptsetup: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("cryptsetup failed ({status})"))
    }
}

fn redact(command: &[String]) -> Vec<String> {
    let mut redacted = command.to_vec();
    for index in 0..redacted.len() {
        if redacted[index] == "--key-file" && index + 1 < redacted.len() {
            redacted[index + 1] = "<keyfile>".to_string();
        }
    }
    redacted
}

/// Partition the target disk. Separated from the rest so a resumed install can
/// skip it without touching the partition table again.
pub fn apply_partitions(plan: &StoragePlan, dry_run: bool) -> Result<(), String> {
    if !dry_run {
        if plan.config.dualboot {
            validate_dualboot_target(plan)?;
        } else {
            validate_target(plan)?;
        }
    }
    if plan.config.dualboot {
        let commands = dualboot_partition_commands(plan);
        if commands.is_empty() {
            if dry_run {
                println!("   (no new partitions; existing disk layout is preserved)");
            }
            return Ok(());
        }
        let script = dualboot_partition_script(plan);
        if dry_run {
            println!("   $ sfdisk --append {} <<'EOF'", plan.config.disk);
            for line in script.lines() {
                println!("     {line}");
            }
            println!("   EOF");
        } else {
            execute_sfdisk_append(&plan.config.disk, &script)?;
        }
        for command in commands.iter().skip(1) {
            disk::execute(command, dry_run)?;
        }
        if !dry_run {
            let mut missing = Vec::new();
            for _ in 0..50 {
                missing = plan
                    .partitions
                    .iter()
                    .filter(|partition| !Path::new(&partition.device).exists())
                    .map(|partition| partition.device.clone())
                    .collect();
                if missing.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if !missing.is_empty() {
                return Err(format!(
                    "new partition device(s) did not appear: {}",
                    missing.join(", ")
                ));
            }
        }
        return Ok(());
    }
    for command in partition_commands(plan) {
        disk::execute(&command, dry_run)?;
    }
    Ok(())
}

/// Create LUKS/LVM containers and filesystems.
pub fn apply_format(plan: &StoragePlan, dry_run: bool) -> Result<(), String> {
    for command in format_commands(plan) {
        if command.first().map(|s| s.as_str()) == Some("cryptsetup") {
            execute_cryptsetup(&command, dry_run)?;
        } else {
            disk::execute(&command, dry_run)?;
        }
    }
    if !dry_run {
        // Let udev settle so the mapper/LV nodes exist before mounting.
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Ok(())
}

fn active_swaps() -> Vec<String> {
    fs::read_to_string("/proc/swaps")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next().map(str::to_string))
        .collect()
}

fn is_swap_active(path: &str) -> bool {
    active_swaps().iter().any(|active| active == path)
}

fn execute_mount_commands(plan: &StoragePlan, target: &str, dry_run: bool) -> Result<(), String> {
    for command in mount_commands(plan, target) {
        if command.first().map(String::as_str) == Some("swapon")
            && command.get(1).is_some_and(|device| is_swap_active(device))
        {
            continue;
        }
        disk::execute(&command, dry_run)?;
    }
    Ok(())
}

/// Create Btrfs subvolumes, mount everything, and set up swap.
pub fn apply_mount(plan: &StoragePlan, target: &str, dry_run: bool) -> Result<(), String> {
    for command in btrfs_subvolume_commands(plan, target) {
        disk::execute(&command, dry_run)?;
    }
    execute_mount_commands(plan, target, dry_run)?;
    if let Swap::File { size_mib } = &plan.config.swap {
        create_swap_file(plan, target, *size_mib, dry_run)?;
    }
    Ok(())
}

/// Mount an already formatted plan (resume) without recreating subvolumes or
/// swap files.
pub fn mount_existing(plan: &StoragePlan, target: &str, dry_run: bool) -> Result<(), String> {
    execute_mount_commands(plan, target, dry_run)?;
    if let Swap::File { .. } = &plan.config.swap {
        let swap = format!("{}/swapfile", target.trim_end_matches('/'));
        if !is_swap_active(&swap) && (dry_run || Path::new(&swap).exists()) {
            disk::execute(&["swapon".to_string(), swap], dry_run)?;
        }
    }
    Ok(())
}

/// Execute the complete storage plan. `target` must be an empty mount point.
pub fn apply(plan: &StoragePlan, target: &str, dry_run: bool) -> Result<(), String> {
    apply_partitions(plan, dry_run)?;
    apply_format(plan, dry_run)?;
    apply_mount(plan, target, dry_run)
}

/// Tear down mounts, swap, LVM and LUKS containers created by the plan.
pub fn unmount(plan: &StoragePlan, target: &str, dry_run: bool) -> Result<(), String> {
    for command in unmount_commands(plan, target) {
        // `swapoff` fails when the device is not active, which is common on a
        // resumed install. Only touch swaps this plan actually activated.
        if command.first().map(String::as_str) == Some("swapoff")
            && command.get(1).is_some_and(|device| !is_swap_active(device))
        {
            continue;
        }
        disk::execute(&command, dry_run)?;
    }
    Ok(())
}

fn create_swap_file(
    plan: &StoragePlan,
    target: &str,
    size_mib: u64,
    dry_run: bool,
) -> Result<(), String> {
    let swap = format!("{}/swapfile", target.trim_end_matches('/'));
    if plan.config.root_fs == RootFs::Btrfs {
        disk::execute(
            &[
                "btrfs".to_string(),
                "filesystem".to_string(),
                "mkswapfile".to_string(),
                "--size".to_string(),
                format!("{size_mib}M"),
                swap.clone(),
            ],
            dry_run,
        )?;
    } else {
        disk::execute(
            &[
                "fallocate".to_string(),
                "-l".to_string(),
                format!("{size_mib}M"),
                swap.clone(),
            ],
            dry_run,
        )?;
        disk::execute(
            &["chmod".to_string(), "600".to_string(), swap.clone()],
            dry_run,
        )?;
        disk::execute(&["mkswap".to_string(), swap.clone()], dry_run)?;
    }
    if !is_swap_active(&swap) {
        disk::execute(&["swapon".to_string(), swap.clone()], dry_run)?;
    }
    Ok(())
}

/// Write the zram configuration for the selected init system. Must run after
/// package extraction, because the companion packages ship their own defaults.
pub fn write_zram_config(
    target: &Path,
    init: &str,
    size_mib: u64,
    dry_run: bool,
) -> Result<(), String> {
    if init == "systemd" {
        // systemd-zram-generator creates and activates the device on boot.
        let path = target.join("etc/systemd/zram-generator.conf");
        let content = format!(
            "# Written by citstrap\n# Cap zram swap at {size_mib} MiB with zram-generator.\n[zram0]\nzram-size = {size_mib}\ncompression-algorithm = zstd\nswap-priority = 100\n"
        );
        if dry_run {
            println!("   write {}", path.display());
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        return fs::write(&path, content).map_err(|e| e.to_string());
    }

    // zramen-runit reads its configuration from the service directory.
    let path = target.join("etc/runit/sv/zramen").join("conf");
    let content = format!(
        "# Written by citstrap\n# Cap zram swap at {size_mib} MiB (ZRAM_SIZE is a percentage).\nZRAM_SIZE=100\nZRAM_MAX_SIZE={size_mib}\n"
    );
    if dry_run {
        println!("   write {}", path.display());
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&path, content).map_err(|e| e.to_string())
}

/// Kernel command-line additions for encryption/LVM/root.
pub fn kernel_cmdline(plan: &StoragePlan, root_uuid: &str) -> String {
    let mut parts = Vec::new();
    if plan.crypt_device.is_some() {
        // `root_uuid` is the LUKS UUID for an encrypted root, because the
        // filesystem UUID is hidden inside the mapper device.
        parts.push(format!("cryptdevice=UUID={root_uuid}:{CRYPT_NAME}"));
    }
    if let Some(root) = plan.lvm_device.as_ref().or(plan.crypt_device.as_ref()) {
        parts.push(format!("root={root}"));
    } else {
        parts.push(format!("root=UUID={root_uuid}"));
    }
    if plan.btrfs_subvolumes() {
        parts.push("rootflags=subvol=@".to_string());
    }
    if plan.config.encryption.key_file().is_some() {
        // The key file is copied into the initramfs at this path.
        parts.push("cryptkey=rootfs:/crypto_keyfile.bin".to_string());
    }
    parts.push("rw".to_string());
    parts.join(" ")
}

/// How `/` is named in fstab: a mapper path, or the filesystem UUID.
pub fn root_source(plan: &StoragePlan, root_uuid: &str) -> String {
    if let Some(root) = plan.lvm_device.as_ref().or(plan.crypt_device.as_ref()) {
        root.clone()
    } else {
        format!("UUID={root_uuid}")
    }
}

/// fstab root and swap entries for the mounted storage plan.
pub fn fstab_root(plan: &StoragePlan, root_uuid: &str, swap_uuid: Option<&str>) -> String {
    let mut options = plan.config.mount_options.clone();
    if plan.btrfs_subvolumes() {
        options.push("subvol=@".to_string());
    }
    if options.is_empty() {
        options.push("defaults".to_string());
    }
    let mut lines = vec![format!(
        "{} / {} {} 0 1",
        root_source(plan, root_uuid),
        plan.config.root_fs.as_str(),
        options.join(",")
    )];
    if plan.btrfs_subvolumes() {
        for (subvolume, mountpoint) in [
            ("@home", "/home"),
            ("@log", "/var/log"),
            ("@snapshots", "/.snapshots"),
        ] {
            lines.push(format!(
                "{} {mountpoint} btrfs subvol={subvolume} 0 0",
                root_source(plan, root_uuid)
            ));
        }
    }
    match &plan.config.swap {
        Swap::File { .. } => lines.push("/swapfile none swap defaults 0 0".to_string()),
        Swap::Partition { .. } => {
            if let Some(swap) = &plan.swap_partition {
                let source = swap_uuid
                    .map(|uuid| format!("UUID={uuid}"))
                    .unwrap_or_else(|| swap.clone());
                lines.push(format!("{source} none swap defaults 0 0"));
            }
        }
        _ => {}
    }
    lines.join("\n")
}

#[derive(Debug, Clone)]
struct MountEntry {
    root: String,
    mountpoint: String,
    fstype: String,
    source: String,
}

fn unescape_mount_field(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn mount_entries() -> Vec<MountEntry> {
    let Ok(text) = fs::read_to_string("/proc/self/mountinfo") else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(separator) = fields.iter().position(|field| *field == "-") else {
            continue;
        };
        if fields.len() < separator + 3 || fields.len() < 5 {
            continue;
        }
        entries.push(MountEntry {
            root: unescape_mount_field(fields[3]),
            mountpoint: unescape_mount_field(fields[4]),
            fstype: fields[separator + 1].to_string(),
            source: unescape_mount_field(fields[separator + 2]),
        });
    }
    entries
}

/// Build a storage plan from the target's current mounts. Used by the
/// pacstrap-style `cit-bootstrap --no-storage` / already-mounted mode, where
/// the user partitioned, formatted and mounted the target themselves.
pub fn plan_from_mounts(
    config: &StorageConfig,
    target: &str,
    dry_run: bool,
) -> Result<StoragePlan, String> {
    let target = target.trim_end_matches('/');
    let mut config = config.clone();

    if dry_run {
        return Ok(StoragePlan {
            config,
            partitions: Vec::new(),
            esp: String::new(),
            root_partition: "dry-run-root".to_string(),
            swap_partition: None,
            crypt_device: None,
            lvm_device: None,
            root_device: "dry-run-root".to_string(),
            esp_new: false,
            sector_size: 512,
        });
    }

    let mounts = mount_entries();
    let root = mounts
        .iter()
        .find(|entry| entry.mountpoint == target)
        .ok_or_else(|| {
            format!(
                "target '{}' is not a mount point; mount the root filesystem there first or pass --disk for guided storage",
                target
            )
        })?;
    if root.source.is_empty() || root.source == "overlay" || root.source == "tmpfs" {
        return Err(format!(
            "target '{}' is mounted from '{}', not a block device",
            target, root.source
        ));
    }

    let mut esp = String::new();
    if config.dualboot {
        // In dual-boot mode `/boot` stays on the root filesystem so it cannot
        // collide with another OS's kernels; the existing ESP is mounted at
        // `/boot/efi`.
        if config.firmware == Firmware::Uefi {
            let candidate = format!("{target}/boot/efi");
            if let Some(entry) = mounts.iter().find(|entry| entry.mountpoint == candidate) {
                esp = entry.source.clone();
            } else {
                return Err(format!(
                    "dual-boot manual mount requires the existing ESP mounted at {candidate}"
                ));
            }
        }
    } else {
        let mut candidates = vec![format!("{target}/boot"), format!("{target}/efi")];
        candidates.push(format!("{target}/boot/efi"));
        for candidate in candidates {
            if let Some(entry) = mounts.iter().find(|entry| entry.mountpoint == candidate) {
                esp = entry.source.clone();
                break;
            }
        }
    }

    // Preserve an explicit btrfs subvolume mount (for example `subvol=/@`) in
    // the generated fstab unless the guided subvolume layout is requested.
    if root.fstype == "btrfs" && !config.btrfs_subvolumes {
        let subvolume = root.root.trim_start_matches('/');
        if !subvolume.is_empty() {
            let option = format!("subvol={subvolume}");
            config
                .mount_options
                .retain(|item| !item.starts_with("subvol="));
            config.mount_options.push(option);
        }
    }

    let swap_partition = active_swaps()
        .into_iter()
        .find(|path| path.starts_with("/dev/"));

    Ok(StoragePlan {
        config,
        partitions: Vec::new(),
        esp,
        root_partition: root.source.clone(),
        swap_partition,
        crypt_device: None,
        lvm_device: None,
        root_device: root.source.clone(),
        esp_new: false,
        sector_size: 512,
    })
}

/// Re-open LUKS/LVM containers and mount an already formatted plan. This is
/// used by `cit-chroot --mount` after a reboot or a separately mounted target.
pub fn activate_existing(plan: &StoragePlan, target: &str, dry_run: bool) -> Result<(), String> {
    if let Some(crypt) = &plan.crypt_device {
        if dry_run || !Path::new(crypt).exists() {
            let mut command = vec![
                "cryptsetup".to_string(),
                "open".to_string(),
                "--type".to_string(),
                "luks2".to_string(),
            ];
            command.extend(crypt_key_args(&plan.config.encryption));
            command.push(plan.root_partition.clone());
            command.push(CRYPT_NAME.to_string());
            execute_cryptsetup(&command, dry_run)?;
            if !dry_run {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    if plan.lvm() {
        if let Some(device) = &plan.lvm_device {
            if dry_run || !Path::new(device).exists() {
                disk::execute(
                    &[
                        "vgchange".to_string(),
                        "-ay".to_string(),
                        VG_NAME.to_string(),
                    ],
                    dry_run,
                )?;
                if !dry_run {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        }
    }
    mount_existing(plan, target, dry_run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::citstrap::model::{Bootloader, InstallConfig};

    fn config() -> StorageConfig {
        StorageConfig {
            disk: "/dev/vda".to_string(),
            firmware: Firmware::Uefi,
            ..StorageConfig::default()
        }
    }

    #[test]
    fn uefi_layout_ends_with_the_root_partition() {
        let plan = build_plan(&config()).unwrap();
        assert_eq!(plan.esp, "/dev/vda1");
        assert_eq!(plan.root_partition, "/dev/vda2");
        assert_eq!(plan.root_device, "/dev/vda2");
        assert!(plan.config.swap == Swap::None);
    }

    #[test]
    fn bios_and_swap_add_partitions_in_order() {
        let mut config = config();
        config.firmware = Firmware::Bios;
        config.swap = Swap::Partition { size_mib: 1024 };
        let plan = build_plan(&config).unwrap();
        assert_eq!(plan.partitions[0].role, Role::BiosBoot);
        assert_eq!(plan.partitions[1].role, Role::Esp);
        assert_eq!(plan.partitions[2].role, Role::Swap);
        assert_eq!(plan.partitions[3].role, Role::Root);
        assert_eq!(plan.swap_partition.as_deref(), Some("/dev/vda3"));
    }

    #[test]
    fn luks_and_lvm_stack_in_the_right_order() {
        let mut config = config();
        config.encryption = Encryption::Luks2 { key_file: None };
        config.lvm = true;
        let plan = build_plan(&config).unwrap();
        assert_eq!(
            plan.crypt_device.as_deref(),
            Some("/dev/mapper/citadel_crypt")
        );
        assert_eq!(plan.lvm_device.as_deref(), Some("/dev/mapper/citadel-root"));
        assert_eq!(plan.root_device, "/dev/mapper/citadel-root");
        let commands = format_commands(&plan);
        let rendered: Vec<String> = commands.iter().map(|c| c.join(" ")).collect();
        assert!(rendered
            .iter()
            .any(|c| c.starts_with("cryptsetup luksFormat")));
        assert!(rendered.iter().any(|c| c.starts_with("pvcreate")));
        assert!(rendered.iter().any(|c| c.starts_with("lvcreate")));
        assert!(rendered
            .iter()
            .any(|c| c.contains("/dev/mapper/citadel-root")));
    }

    #[test]
    fn btrfs_mounts_subvolumes() {
        let mut config = config();
        config.root_fs = RootFs::Btrfs;
        config.btrfs_subvolumes = true;
        let plan = build_plan(&config).unwrap();
        let commands = mount_commands(&plan, "/mnt");
        let rendered: Vec<String> = commands.iter().map(|c| c.join(" ")).collect();
        assert!(rendered.iter().any(|c| c.contains("subvol=@")));
        assert!(rendered.iter().any(|c| c.contains("subvol=@home")));
        assert!(rendered.iter().any(|c| c.contains("subvol=@snapshots")));
    }

    #[test]
    fn kernel_cmdline_uses_cryptdevice_for_encrypted_roots() {
        let mut config = config();
        config.encryption = Encryption::Luks2 { key_file: None };
        let plan = build_plan(&config).unwrap();
        let cmdline = kernel_cmdline(&plan, "ignored");
        assert!(cmdline.contains("cryptdevice=UUID="));
        assert!(
            cmdline.contains("cryptdevice=UUID=:citadel_crypt")
                || cmdline.contains("citadel_crypt")
        );
        assert!(cmdline.contains("root=/dev/mapper/citadel_crypt"));
    }

    #[test]
    fn fstab_includes_btrfs_subvolumes_and_swap() {
        let mut config = config();
        config.root_fs = RootFs::Btrfs;
        config.btrfs_subvolumes = true;
        config.swap = Swap::File { size_mib: 2048 };
        let plan = build_plan(&config).unwrap();
        let fstab = fstab_root(&plan, "root-uuid", None);
        assert!(fstab.contains("UUID=root-uuid / btrfs subvol=@ 0 1"));
        assert!(fstab.contains("/home btrfs subvol=@home"));
        assert!(fstab.contains("/swapfile none swap defaults 0 0"));
    }

    #[test]
    fn unmount_only_touches_the_plans_swap() {
        let mut config = config();
        config.swap = Swap::Partition { size_mib: 1024 };
        let plan = build_plan(&config).unwrap();
        let commands = unmount_commands(&plan, "/mnt");
        let rendered: Vec<String> = commands.iter().map(|c| c.join(" ")).collect();
        assert!(rendered.iter().any(|c| c == "swapoff /dev/vda2"));
        assert!(!rendered.iter().any(|c| c.contains("swapoff -a")));
    }

    #[test]
    fn fstab_prefers_the_swap_uuid() {
        let mut config = config();
        config.swap = Swap::Partition { size_mib: 1024 };
        let plan = build_plan(&config).unwrap();
        let fstab = fstab_root(&plan, "root-uuid", Some("swap-uuid"));
        assert!(fstab.contains("UUID=swap-uuid none swap defaults 0 0"));
        assert!(!fstab.contains("/dev/vda2 none swap"));
    }

    #[test]
    fn keyfile_cmdline_points_at_the_initramfs_key() {
        let mut config = config();
        config.encryption = Encryption::Luks2 {
            key_file: Some(std::path::PathBuf::from("/tmp/key")),
        };
        let plan = build_plan(&config).unwrap();
        let cmdline = kernel_cmdline(&plan, "ignored");
        assert!(cmdline.contains("cryptkey=rootfs:/crypto_keyfile.bin"));
    }

    fn gpt_dualboot_layout() -> DiskLayout {
        DiskLayout {
            path: "/dev/vda".to_string(),
            label: "gpt".to_string(),
            sector_size: 512,
            first_usable: 2048,
            last_usable: 20 * 1024 * 1024 * 1024 / 512 - 1,
            partitions: vec![
                PartitionInfo {
                    number: 1,
                    device: "/dev/vda1".to_string(),
                    start: 2048,
                    size: 1024 * 1024,
                    type_id: ESP_GUID.to_string(),
                    name: Some("EFI".to_string()),
                    fstype: Some("vfat".to_string()),
                },
                PartitionInfo {
                    number: 2,
                    device: "/dev/vda2".to_string(),
                    start: 1050624,
                    size: 5 * 1024 * 1024 * 1024 / 512,
                    type_id: LINUX_FS_GUID.to_string(),
                    name: Some("ExistingOS".to_string()),
                    fstype: Some("ext4".to_string()),
                },
            ],
        }
    }

    fn dualboot_config() -> StorageConfig {
        let mut config = config();
        config.dualboot = true;
        config
    }

    #[test]
    fn dualboot_uefi_reuses_esp_and_allocates_root_in_free_space() {
        let layout = gpt_dualboot_layout();
        let plan = build_dualboot_plan(&dualboot_config(), &layout).unwrap();
        assert_eq!(plan.esp, "/dev/vda1");
        assert!(!plan.esp_new);
        assert_eq!(plan.root_partition, "/dev/vda3");
        assert_eq!(plan.root_device, "/dev/vda3");
        assert_eq!(plan.partitions.len(), 1);
        assert_eq!(plan.partitions[0].role, Role::Root);
        assert_eq!(plan.partitions[0].number, 3);
        assert_eq!(plan.partitions[0].start_sector, Some(11536384));

        let script = dualboot_partition_script(&plan);
        assert!(script.contains("start=11536384"));
        assert!(script.contains("type=0FC63DAF-8483-4772-8E79-3D69D8477DE4"));
        assert!(script.contains("name=\"CitadelOS root\""));
        assert!(!script.contains("--zap-all"));

        let formats: Vec<String> = format_commands(&plan).iter().map(|c| c.join(" ")).collect();
        assert!(!formats.iter().any(|c| c.starts_with("mkfs.vfat")));
        assert!(formats.iter().any(|c| c.starts_with("mkfs.ext4")));
        assert!(formats.iter().any(|c| c.contains("/dev/vda3")));

        let mounts: Vec<String> = mount_commands(&plan, "/mnt")
            .iter()
            .map(|c| c.join(" "))
            .collect();
        assert!(mounts.iter().any(|c| c == "mount /dev/vda3 /mnt"));
        assert!(mounts.iter().any(|c| c == "mkdir -p /mnt/boot/efi"));
        assert!(mounts.iter().any(|c| c == "mount /dev/vda1 /mnt/boot/efi"));
        assert!(!mounts.iter().any(|c| c == "mount /dev/vda1 /mnt/boot"));
    }

    #[test]
    fn dualboot_uefi_creates_an_esp_when_the_disk_has_none() {
        let mut layout = gpt_dualboot_layout();
        layout.partitions = vec![PartitionInfo {
            number: 1,
            device: "/dev/vda1".to_string(),
            start: 2048,
            size: 5 * 1024 * 1024 * 1024 / 512,
            type_id: LINUX_FS_GUID.to_string(),
            name: Some("ExistingOS".to_string()),
            fstype: Some("ext4".to_string()),
        }];
        let mut config = dualboot_config();
        config.esp_size_mib = 256;
        let plan = build_dualboot_plan(&config, &layout).unwrap();
        assert!(plan.esp_new);
        assert_eq!(plan.esp, "/dev/vda2");
        assert_eq!(plan.root_partition, "/dev/vda3");
        assert_eq!(plan.partitions.len(), 2);
        assert_eq!(plan.partitions[0].role, Role::Esp);
        assert_eq!(plan.partitions[0].size_mib, Some(256));
        assert_eq!(plan.partitions[1].role, Role::Root);

        let formats: Vec<String> = format_commands(&plan).iter().map(|c| c.join(" ")).collect();
        assert!(formats
            .iter()
            .any(|c| c == "mkfs.vfat -F32 -n CITADEL_ESP /dev/vda2"));
        let script = dualboot_partition_script(&plan);
        assert!(script.contains("type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B"));
    }

    #[test]
    fn dualboot_bios_gpt_creates_bios_boot_and_does_not_use_esp() {
        let layout = gpt_dualboot_layout();
        let mut config = dualboot_config();
        config.firmware = Firmware::Bios;
        let plan = build_dualboot_plan(&config, &layout).unwrap();
        assert!(plan.esp.is_empty());
        assert_eq!(plan.partitions.len(), 2);
        assert_eq!(plan.partitions[0].role, Role::BiosBoot);
        assert_eq!(plan.partitions[0].number, 3);
        assert_eq!(plan.partitions[1].role, Role::Root);
        assert_eq!(plan.partitions[1].number, 4);

        let formats: Vec<String> = format_commands(&plan).iter().map(|c| c.join(" ")).collect();
        assert!(!formats.iter().any(|c| c.starts_with("mkfs.vfat")));
        let mounts: Vec<String> = mount_commands(&plan, "/mnt")
            .iter()
            .map(|c| c.join(" "))
            .collect();
        assert!(!mounts.iter().any(|c| c.contains("/boot/efi")));
        assert!(mounts.iter().any(|c| c == "mkdir -p /mnt/boot"));
        let script = dualboot_partition_script(&plan);
        assert!(script.contains("type=21686148-6449-6E6F-744E-656564454649"));
    }

    #[test]
    fn dualboot_bios_gpt_reuses_an_existing_bios_boot_partition() {
        let mut layout = gpt_dualboot_layout();
        layout.partitions.insert(
            0,
            PartitionInfo {
                number: 1,
                device: "/dev/vda1".to_string(),
                start: 2048,
                size: 2048,
                type_id: BIOS_BOOT_GUID.to_string(),
                name: Some("BIOS boot".to_string()),
                fstype: None,
            },
        );
        layout.partitions[1].number = 2;
        layout.partitions[1].device = "/dev/vda2".to_string();
        layout.partitions[2].number = 3;
        layout.partitions[2].device = "/dev/vda3".to_string();
        let mut config = dualboot_config();
        config.firmware = Firmware::Bios;
        let plan = build_dualboot_plan(&config, &layout).unwrap();
        assert_eq!(plan.partitions.len(), 1);
        assert_eq!(plan.partitions[0].role, Role::Root);
        assert_eq!(plan.partitions[0].number, 4);
    }

    #[test]
    fn dualboot_can_reuse_explicit_root_and_esp_without_touching_the_table() {
        let layout = gpt_dualboot_layout();
        let mut config = dualboot_config();
        config.esp_partition = Some("/dev/vda1".to_string());
        config.reuse_root_partition = Some("/dev/vda2".to_string());
        let plan = build_dualboot_plan(&config, &layout).unwrap();
        assert!(plan.partitions.is_empty());
        assert!(dualboot_partition_commands(&plan).is_empty());
        assert_eq!(plan.esp, "/dev/vda1");
        assert_eq!(plan.root_partition, "/dev/vda2");

        let formats: Vec<String> = format_commands(&plan).iter().map(|c| c.join(" ")).collect();
        assert_eq!(formats.len(), 1);
        assert!(formats[0].starts_with("mkfs.ext4 -F -L CitadelOS /dev/vda2"));
        let mounts: Vec<String> = mount_commands(&plan, "/mnt")
            .iter()
            .map(|c| c.join(" "))
            .collect();
        assert!(mounts.iter().any(|c| c == "mount /dev/vda2 /mnt"));
        assert!(mounts.iter().any(|c| c == "mount /dev/vda1 /mnt/boot/efi"));
    }

    #[test]
    fn dualboot_root_size_and_swap_are_allocated_in_order() {
        let layout = gpt_dualboot_layout();
        let mut config = dualboot_config();
        config.root_size_mib = Some(10_000);
        config.swap = Swap::Partition { size_mib: 1024 };
        let plan = build_dualboot_plan(&config, &layout).unwrap();
        assert_eq!(plan.partitions.len(), 2);
        assert_eq!(plan.partitions[0].role, Role::Swap);
        assert_eq!(plan.partitions[0].number, 3);
        assert_eq!(plan.partitions[0].size_mib, Some(1024));
        assert_eq!(plan.partitions[0].start_sector, Some(11536384));
        assert_eq!(plan.partitions[1].role, Role::Root);
        assert_eq!(plan.partitions[1].number, 4);
        assert_eq!(plan.partitions[1].size_mib, Some(10_000));
        assert_eq!(
            plan.partitions[1].start_sector,
            Some(11536384 + 1024 * 2048)
        );
        assert_eq!(plan.swap_partition.as_deref(), Some("/dev/vda3"));
    }

    #[test]
    fn dualboot_rejects_uefi_on_mbr_and_disks_without_free_space() {
        let mut layout = gpt_dualboot_layout();
        layout.label = "dos".to_string();
        let err = build_dualboot_plan(&dualboot_config(), &layout).unwrap_err();
        assert!(err.contains("GPT"));

        let mut layout = gpt_dualboot_layout();
        layout.partitions[1].size = layout.last_usable - layout.partitions[1].start;
        let err = build_dualboot_plan(&dualboot_config(), &layout).unwrap_err();
        assert!(err.contains("not enough unallocated space"));
    }

    #[test]
    fn sfdisk_json_parses_gpt_nodes_and_free_regions() {
        let json = r#"{
          "partitiontable": {
            "label": "gpt",
            "firstlba": 2048,
            "lastlba": 41943006,
            "sectorsize": 512,
            "partitions": [
              { "node": "/dev/vda1", "start": 2048, "size": 2097152,
                "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "name": "EFI" },
              { "node": "/dev/vda2", "start": 2099200, "size": 10485760,
                "type": "0FC63DAF-8483-4772-8E79-3D69D8477DE4", "name": "Linux" }
            ]
          }
        }"#;
        let layout = parse_sfdisk_layout("/dev/vda", json, 20 * 1024 * 1024 * 1024).unwrap();
        assert!(layout.is_gpt());
        assert_eq!(layout.partitions.len(), 2);
        assert_eq!(layout.partitions[0].device, "/dev/vda1");
        assert_eq!(layout.partitions[0].number, 1);
        assert_eq!(layout.partitions[1].number, 2);
        assert_eq!(layout.first_usable, 2048);
        assert_eq!(layout.last_usable, 41943006);
        assert_eq!(free_regions(&layout), vec![(12584960, 14334)]);
    }

    #[test]
    fn sfdisk_json_parses_dos_tables_without_lba_limits() {
        let json = r#"{
          "partitiontable": {
            "label": "dos",
            "sectorsize": 512,
            "partitions": [
              { "node": "/dev/sda1", "start": 2048, "size": 10485760, "type": "83" }
            ]
          }
        }"#;
        let layout = parse_sfdisk_layout("/dev/sda", json, 20 * 1024 * 1024 * 1024).unwrap();
        assert!(!layout.is_gpt());
        assert_eq!(layout.partitions[0].number, 1);
        assert_eq!(layout.partitions[0].type_id, "83");
        assert_eq!(layout.first_usable, 2048);
        assert_eq!(layout.last_usable, 20 * 1024 * 1024 * 2 - 1);
        assert_eq!(free_regions(&layout), vec![(10487808, 15359)]);
        assert_eq!(usable_numbers(&layout).unwrap(), vec![2, 3, 4]);
    }

    #[test]
    fn dualboot_requires_grub_and_rejects_encryption_or_lvm() {
        let mut config = InstallConfig::default();
        config.storage.dualboot = true;
        config.boot.bootloader = Bootloader::Grub;
        assert!(config.validate().is_ok());
        config.storage.lvm = true;
        assert!(config.validate().is_err());
        config.storage.lvm = false;
        config.storage.encryption = Encryption::Luks2 { key_file: None };
        assert!(config.validate().is_err());
        config.storage.encryption = Encryption::None;
        config.boot.bootloader = Bootloader::Refind;
        assert!(config.validate().is_err());
    }
}
