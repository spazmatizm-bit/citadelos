//! Interactive full-screen installer for citstrap v2.
//!
//! Built on `console` so the installer has a real TUI without pulling in a
//! large terminal framework. Every screen writes into the same validated
//! [`InstallConfig`] used by the CLI path.

use std::path::PathBuf;

use console::{style, Key, Term};

use super::model::{Encryption, Firmware, InstallConfig, Profile, RootFs, Swap};
use super::storage;

pub fn is_interactive() -> bool {
    Term::stdout().is_term()
}

/// Run the guided wizard. Returns Ok(true) when the user confirms the plan.
pub fn run(config: &mut InstallConfig) -> Result<bool, String> {
    let term = Term::stdout();
    if !term.is_term() {
        return Err(
            "the interactive installer needs a terminal (use --yes for unattended installs)"
                .to_string(),
        );
    }

    let disks = storage::discover_disks();
    if disks.is_empty() {
        return Err("no installable block devices were found".to_string());
    }

    if !welcome(&term)? {
        return Ok(false);
    }

    let mut screen = Screen::Disk;
    let mut disk_cursor = 0usize;
    let mut profile_cursor = profile_index(config.profile);
    let mut fs_cursor = fs_index(config.storage.root_fs);

    loop {
        match screen {
            Screen::Disk => {
                match menu(
                    &term,
                    "Target disk",
                    "All data on the selected disk will be erased.",
                    &disks
                        .iter()
                        .map(|disk| {
                            format!(
                                "{:<14} {:>6.1} GiB  {}{}",
                                disk.path,
                                disk.size_gib(),
                                disk.model,
                                if disk.removable { "  [removable]" } else { "" }
                            )
                        })
                        .collect::<Vec<_>>(),
                    disk_cursor,
                )? {
                    Some(index) => {
                        disk_cursor = index;
                        config.storage.disk = disks[index].path.clone();
                        config.storage.firmware = detect_firmware();
                        screen = Screen::Profile;
                    }
                    None => return Ok(false),
                }
            }
            Screen::Profile => {
                let options = vec![
                    "Minimal  — base system, networking, no desktop".to_string(),
                    "Desktop  — KDE Plasma, Firefox, audio, fonts, tools".to_string(),
                    "Custom   — packages supplied in the spec/file".to_string(),
                ];
                match menu(
                    &term,
                    "Installation profile",
                    "The profile decides the package set.",
                    &options,
                    profile_cursor,
                )? {
                    Some(index) => {
                        profile_cursor = index;
                        config.profile =
                            [Profile::Minimal, Profile::Desktop, Profile::Custom][index];
                        if config.profile == Profile::Custom && config.packages.base.is_empty() {
                            let packages = edit_text(
                                &term,
                                "Custom package list (space separated)",
                                "",
                                false,
                            )?;
                            match packages {
                                Some(value) => {
                                    config.packages.base =
                                        value.split_whitespace().map(str::to_string).collect();
                                }
                                None => continue,
                            }
                        }
                        screen = Screen::Filesystem;
                    }
                    None => screen = Screen::Disk,
                }
            }
            Screen::Filesystem => {
                let options = vec![
                    format!("Filesystem      {}", config.storage.root_fs.as_str()),
                    format!(
                        "Btrfs subvolumes {}",
                        if config.storage.btrfs_subvolumes {
                            "on"
                        } else {
                            "off"
                        }
                    ),
                    format!(
                        "Encryption      {}",
                        if config.storage.encryption.enabled() {
                            "LUKS2"
                        } else {
                            "off"
                        }
                    ),
                    format!(
                        "LVM             {}",
                        if config.storage.lvm { "on" } else { "off" }
                    ),
                    format!("Swap            {}", describe_swap(&config.storage.swap)),
                    "Continue".to_string(),
                ];
                match menu(
                    &term,
                    "Storage options",
                    "Enter toggles the selected option.",
                    &options,
                    fs_cursor,
                )? {
                    Some(index) => {
                        fs_cursor = index;
                        match index {
                            0 => {
                                let choices = [RootFs::Ext4, RootFs::Btrfs, RootFs::Xfs];
                                config.storage.root_fs =
                                    choices[(fs_index(config.storage.root_fs) + 1) % choices.len()];
                                if config.storage.root_fs != RootFs::Btrfs {
                                    config.storage.btrfs_subvolumes = false;
                                }
                            }
                            1 => {
                                if config.storage.root_fs == RootFs::Btrfs {
                                    config.storage.btrfs_subvolumes =
                                        !config.storage.btrfs_subvolumes;
                                }
                            }
                            2 => {
                                config.storage.encryption = if config.storage.encryption.enabled() {
                                    Encryption::None
                                } else {
                                    Encryption::Luks2 { key_file: None }
                                };
                            }
                            3 => config.storage.lvm = !config.storage.lvm,
                            4 => {
                                config.storage.swap = next_swap(&config.storage.swap);
                            }
                            5 => {
                                if config.storage.encryption.enabled()
                                    && config.storage.encryption.key_file().is_none()
                                {
                                    let pass = edit_text(&term, "LUKS passphrase", "", true)?;
                                    match pass {
                                        Some(value) => {
                                            std::env::set_var("CITSTRAP_LUKS_PASSPHRASE", value);
                                        }
                                        None => continue,
                                    }
                                }
                                screen = Screen::Identity;
                            }
                            _ => {}
                        }
                    }
                    None => screen = Screen::Profile,
                }
            }
            Screen::Identity => {
                let options = vec![
                    format!("Hostname   {}", config.system.hostname),
                    format!("Username   {}", config.system.username),
                    "Root password  ********".to_string(),
                    "User password  ********".to_string(),
                    format!("Timezone   {}", config.system.timezone),
                    format!("Keymap     {}", config.system.keymap),
                    "Continue".to_string(),
                ];
                match menu(
                    &term,
                    "System identity",
                    "Passwords are used for the new system, not this live session.",
                    &options,
                    0,
                )? {
                    Some(index) => match index {
                        0 => {
                            if let Some(value) =
                                edit_text(&term, "Hostname", &config.system.hostname, false)?
                            {
                                config.system.hostname = value;
                            }
                        }
                        1 => {
                            if let Some(value) =
                                edit_text(&term, "Username", &config.system.username, false)?
                            {
                                config.system.username = value;
                            }
                        }
                        2 => {
                            if let Some(value) = edit_text(&term, "Root password", "", true)? {
                                config.system.root_password = value;
                            }
                        }
                        3 => {
                            if let Some(value) = edit_text(&term, "User password", "", true)? {
                                config.system.user_password = value;
                            }
                        }
                        4 => {
                            if let Some(value) =
                                edit_text(&term, "Timezone", &config.system.timezone, false)?
                            {
                                config.system.timezone = value;
                            }
                        }
                        5 => {
                            if let Some(value) =
                                edit_text(&term, "Keymap", &config.system.keymap, false)?
                            {
                                config.system.keymap = value;
                            }
                        }
                        _ => screen = Screen::Review,
                    },
                    None => screen = Screen::Filesystem,
                }
            }
            Screen::Review => {
                let enabled = !config.services.is_empty();
                let options = vec![
                    format!(
                        "Disk        {} ({})",
                        config.storage.disk,
                        config.storage.firmware.as_str()
                    ),
                    format!("Filesystem  {}", config.storage.root_fs.as_str()),
                    format!(
                        "Encryption  {}",
                        if config.storage.encryption.enabled() {
                            "LUKS2"
                        } else {
                            "none"
                        }
                    ),
                    format!(
                        "LVM         {}",
                        if config.storage.lvm { "yes" } else { "no" }
                    ),
                    format!("Swap        {}", describe_swap(&config.storage.swap)),
                    format!("Profile     {}", config.profile.as_str()),
                    format!("Hostname    {}", config.system.hostname),
                    format!("User        {}", config.system.username),
                    format!(
                        "Services    {}",
                        if enabled {
                            config.services.join(", ")
                        } else {
                            "default".to_string()
                        }
                    ),
                    "INSTALL — erase the disk and continue".to_string(),
                ];
                match menu(
                    &term,
                    "Review",
                    "Press Enter on INSTALL to begin. Esc goes back.",
                    &options,
                    options.len().saturating_sub(1),
                )? {
                    Some(index) if index == options.len() - 1 => {
                        return Ok(true);
                    }
                    Some(_) => {
                        screen = Screen::Identity;
                    }
                    None => screen = Screen::Identity,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Disk,
    Profile,
    Filesystem,
    Identity,
    Review,
}

fn welcome(term: &Term) -> Result<bool, String> {
    loop {
        term.clear_screen().map_err(|e| e.to_string())?;
        term.move_cursor_to(0, 0).map_err(|e| e.to_string())?;
        let logo = [
            "   ______ _ __            __      ____  _____",
            "  / ____(_) /_____ _____  / /___ _/ __ \\/ ___/",
            " / /   / / __/ __ `/ __ \\/ / __ `/ / / /\\__ \\",
            "/ /___/ / /_/ /_/ / /_/ / / /_/ / /_/ /___/ /",
            "\\____/_/\\__/\\__,_/\\____/_/\\__,_/\\____//____/",
        ];
        for line in logo {
            term.write_line(&format!("{}", style(line).cyan().bold()))
                .map_err(|e| e.to_string())?;
        }
        term.write_line("").map_err(|e| e.to_string())?;
        term.write_line(&format!(
            "{}",
            style("CitadelOS installer v2").bold().white()
        ))
        .map_err(|e| e.to_string())?;
        term.write_line("This wizard partitions a disk, installs CitadelOS and configures boot.")
            .map_err(|e| e.to_string())?;
        term.write_line("").map_err(|e| e.to_string())?;
        term.write_line(&format!(
            "{}",
            style("Enter: continue    Esc: cancel").dim()
        ))
        .map_err(|e| e.to_string())?;
        term.flush().map_err(|e| e.to_string())?;
        match term.read_key().map_err(|e| e.to_string())? {
            Key::Enter => return Ok(true),
            Key::Escape | Key::CtrlC => return Ok(false),
            _ => {}
        }
    }
}

fn menu(
    term: &Term,
    title: &str,
    subtitle: &str,
    options: &[String],
    selected: usize,
) -> Result<Option<usize>, String> {
    let mut cursor = selected.min(options.len().saturating_sub(1));
    loop {
        term.clear_screen().map_err(|e| e.to_string())?;
        term.move_cursor_to(0, 0).map_err(|e| e.to_string())?;
        term.write_line(&format!("{}", style(title).cyan().bold()))
            .map_err(|e| e.to_string())?;
        term.write_line(&format!("{}", style(subtitle).dim()))
            .map_err(|e| e.to_string())?;
        term.write_line("----------------------------------------")
            .map_err(|e| e.to_string())?;
        for (index, option) in options.iter().enumerate() {
            if index == cursor {
                term.write_line(&format!("  {} {}", style(">").cyan(), style(option).bold()))
                    .map_err(|e| e.to_string())?;
            } else {
                term.write_line(&format!("    {option}"))
                    .map_err(|e| e.to_string())?;
            }
        }
        term.write_line("").map_err(|e| e.to_string())?;
        term.write_line(&format!(
            "{}",
            style("Up/Down: move   Enter: select   Esc: back").dim()
        ))
        .map_err(|e| e.to_string())?;
        term.flush().map_err(|e| e.to_string())?;
        match term.read_key().map_err(|e| e.to_string())? {
            Key::ArrowUp => cursor = cursor.saturating_sub(1),
            Key::ArrowDown => cursor = (cursor + 1).min(options.len().saturating_sub(1)),
            Key::Enter => return Ok(Some(cursor)),
            Key::Escape => return Ok(None),
            Key::CtrlC => return Err("cancelled".to_string()),
            _ => {}
        }
    }
}

fn edit_text(
    term: &Term,
    label: &str,
    initial: &str,
    secret: bool,
) -> Result<Option<String>, String> {
    let mut value = initial.to_string();
    loop {
        term.clear_screen().map_err(|e| e.to_string())?;
        term.move_cursor_to(0, 0).map_err(|e| e.to_string())?;
        term.write_line(&format!("{}", style(label).cyan().bold()))
            .map_err(|e| e.to_string())?;
        let shown = if secret {
            "*".repeat(value.chars().count())
        } else {
            value.clone()
        };
        term.write_line(&shown).map_err(|e| e.to_string())?;
        term.write_line("").map_err(|e| e.to_string())?;
        term.write_line(&format!(
            "{}",
            style("Enter: accept   Esc: cancel   Backspace: delete").dim()
        ))
        .map_err(|e| e.to_string())?;
        term.flush().map_err(|e| e.to_string())?;
        match term.read_key().map_err(|e| e.to_string())? {
            Key::Enter => return Ok(Some(value)),
            Key::Escape => return Ok(None),
            Key::CtrlC => return Err("cancelled".to_string()),
            Key::Backspace => {
                value.pop();
            }
            Key::Char(c) if !c.is_control() => value.push(c),
            _ => {}
        }
    }
}

fn describe_swap(swap: &Swap) -> String {
    match swap {
        Swap::None => "off".to_string(),
        Swap::File { size_mib } => format!("file {size_mib} MiB"),
        Swap::Partition { size_mib } => format!("partition {size_mib} MiB"),
        Swap::Zram { size_mib } => format!("zram {size_mib} MiB"),
    }
}

fn next_swap(swap: &Swap) -> Swap {
    match swap {
        Swap::None => Swap::File { size_mib: 4096 },
        Swap::File { .. } => Swap::Partition { size_mib: 4096 },
        Swap::Partition { .. } => Swap::Zram { size_mib: 2048 },
        Swap::Zram { .. } => Swap::None,
    }
}

fn profile_index(profile: Profile) -> usize {
    match profile {
        Profile::Minimal => 0,
        Profile::Desktop => 1,
        Profile::Custom => 2,
    }
}

fn fs_index(fs: RootFs) -> usize {
    match fs {
        RootFs::Ext4 => 0,
        RootFs::Btrfs => 1,
        RootFs::Xfs => 2,
    }
}

fn detect_firmware() -> Firmware {
    if std::path::Path::new("/sys/firmware/efi").is_dir() {
        Firmware::Uefi
    } else {
        Firmware::Bios
    }
}

/// The TUI may be embedded by other tools; this keeps the public surface small.
pub fn default_target() -> PathBuf {
    PathBuf::from("/mnt")
}
