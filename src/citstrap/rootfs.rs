//! Turn a mounted target into a bootable Arch/CitadelOS system.
//!
//! Packages are downloaded with the same HTTP layer as `cit` and unpacked with
//! the host `tar`. Post-install scriptlets are run inside the new root on a
//! best-effort basis: a package whose scriptlet needs a tool that has not been
//! installed yet is reported, and the final `mkinitcpio`/`grub` pass still
//! produces a bootable system.

use super::disk::{self, Firmware, Layout};
use crate::config::Config;
use crate::repo::Package;
use colored::Colorize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CITADEL_OS_RELEASE: &str = "NAME=\"CitadelOS\"\nPRETTY_NAME=\"CitadelOS 0.1\"\nID=citadelos\nID_LIKE=\"linux\"\nVERSION_ID=\"0.1\"\nVERSION=\"0.1\"\nVERSION_CODENAME=\"citadelos\"\nHOME_URL=\"https://github.com/spazmatizm-bit/CitadelOS\"\nLOGO=\"citadelos-logo\"\nBUILD_ID=\"citstrap\"\n";
const CITADEL_LOGO: &str = include_str!("../../cit-mk/examples/branding/logo.txt");
const CITADEL_LOGO_PNG: &[u8] = include_bytes!("../../cit-mk/examples/branding/citadelos-logo.png");
const CITADEL_LOGO_64_PNG: &[u8] =
    include_bytes!("../../cit-mk/examples/branding/citadelos-logo-64.png");
const CITADEL_FASTFETCH_CONFIG: &str =
    include_str!("../../cit-mk/examples/branding/fastfetch.jsonc");
const CITADEL_PROFILE_D: &str = "\
# /etc/profile.d/citadel.sh
if [ -n \"$PS1\" ] && [ -t 1 ] && command -v fastfetch >/dev/null 2>&1; then
    clear
    fastfetch
    echo \"\"
fi
";
const CITADEL_CIT_CONF: &str = include_str!("../../cit-mk/examples/cit.conf");

#[derive(Debug, Clone)]
pub struct SystemConfig {
    pub hostname: String,
    pub username: String,
    pub root_password: String,
    pub user_password: String,
    pub timezone: String,
    pub locale: String,
    pub keymap: String,
    pub init: String,
    pub root_fs: String,
    pub kernel: String,
    pub firmware: Firmware,
    /// Install alongside an existing OS: kernels stay on the root filesystem
    /// and the shared ESP is mounted at `/boot/efi`.
    pub dualboot: bool,
}

impl SystemConfig {
    pub fn echo(&self) -> String {
        format!(
            "hostname={}, user={}, fs={}, init={}, kernel={}, boot={}, tz={}, locale={}, keymap={}",
            self.hostname,
            self.username,
            self.root_fs,
            self.init,
            self.kernel,
            self.firmware.as_str(),
            self.timezone,
            self.locale,
            self.keymap
        )
    }
}

/// Download every package into `cache`.
///
/// Returns the archives in installation order. A package that already exists
/// in the cache is reused and still verified.
pub fn prepare_packages(
    packages: &[Package],
    cache: &Path,
    dry_run: bool,
) -> Result<Vec<(Package, PathBuf, String)>, String> {
    let config = Config::load();
    let mut archives = Vec::new();

    if !dry_run {
        fs::create_dir_all(cache)
            .map_err(|e| format!("cannot create package cache {}: {}", cache.display(), e))?;
    }

    for pkg in packages {
        let repo = config
            .repos
            .iter()
            .find(|repo| repo.name == pkg.repo)
            .ok_or_else(|| format!("repository '{}' is not configured", pkg.repo))?;
        if repo.repo_type != "arch" {
            return Err(format!(
                "citstrap currently installs from Arch-style repositories; '{}' is '{}'",
                repo.name, repo.repo_type
            ));
        }

        let filename = pkg.filename.clone().unwrap_or_else(|| guess_filename(pkg));
        let url = format!("{}/{}", repo.url.trim_end_matches('/'), filename);
        let path = cache.join(&filename);

        if dry_run {
            println!("   download {} [{}]", url, pkg.name);
            archives.push((pkg.clone(), path, url));
            continue;
        }

        if !path.exists() {
            println!("   fetching {}-{}", pkg.name, pkg.version);
            crate::fetch::download_file(&url, &path.to_string_lossy(), &pkg.name)?;
        }
        verify_sha256(&path, pkg.sha256.as_deref())?;
        archives.push((pkg.clone(), path, url));
    }

    Ok(archives)
}

fn guess_filename(pkg: &Package) -> String {
    let arch = crate::arch::arch();
    let zst = format!("{}-{}-{}.pkg.tar.zst", pkg.name, pkg.version, arch);
    if pkg.version.contains(':') {
        // Arch keeps the epoch colon in the file name.
        return zst;
    }
    zst
}

fn verify_sha256(path: &Path, expected: Option<&str>) -> Result<(), String> {
    let Some(expected) = expected.filter(|value| !value.trim().is_empty()) else {
        return Ok(());
    };
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(format!(
            "checksum mismatch for {}: expected {}, got {}",
            path.display(),
            expected,
            actual
        ))
    }
}

fn tar_base(pkg_path: &Path, root: &Path) -> Vec<String> {
    vec![
        "tar".to_string(),
        // Package filenames such as `grub-2:2.16-1-x86_64.pkg.tar.zst`
        // contain a colon, which GNU tar otherwise interprets as a remote
        // host.
        "--force-local".to_string(),
        "-xpf".to_string(),
        pkg_path.to_string_lossy().to_string(),
        "-C".to_string(),
        root.to_string_lossy().to_string(),
        "--numeric-owner".to_string(),
        "--exclude=.PKGINFO".to_string(),
        "--exclude=.BUILDINFO".to_string(),
        "--exclude=.MTREE".to_string(),
        "--exclude=.INSTALL".to_string(),
    ]
}

pub fn extract_package(pkg_path: &Path, root: &Path, dry_run: bool) -> Result<(), String> {
    disk::execute(&tar_base(pkg_path, root), dry_run)
}

fn scriptlet_body(pkg_path: &Path) -> Option<String> {
    let output = Command::new("tar")
        .args([
            "--force-local",
            "-xOf",
            &pkg_path.to_string_lossy(),
            ".INSTALL",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let body = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if body.is_empty() {
        None
    } else {
        Some(body)
    }
}

fn has_shell(root: &Path) -> bool {
    root.join("bin/bash").exists() || root.join("usr/bin/bash").exists()
}

/// Run one scriptlet phase (`pre_install` / `post_install`) inside the target.
pub fn run_scriptlet(
    pkg_path: &Path,
    pkg: &Package,
    root: &Path,
    phase: &str,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        return Ok(());
    }
    let Some(body) = scriptlet_body(pkg_path) else {
        return Ok(());
    };
    if !has_shell(root) {
        eprintln!(
            "   ! {} {} scriptlet skipped (no shell in target yet)",
            pkg.name, phase
        );
        return Ok(());
    }

    let script_name = format!(".cit-{}-{}.sh", phase, pkg.name);
    let script_path = root.join("tmp").join(&script_name);
    fs::create_dir_all(root.join("tmp"))
        .map_err(|e| format!("cannot create /tmp in target: {}", e))?;
    fs::write(&script_path, &body)
        .map_err(|e| format!("cannot write scriptlet {}: {}", script_path.display(), e))?;
    let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700));

    let command = format!(
        "if . /tmp/{script}; then if command -v {phase} >/dev/null 2>&1; then {phase} '{}'; fi; fi",
        shell_single_quote(&pkg.version),
        script = script_name,
        phase = phase,
    );
    let result = chroot(root, &command, false);
    let _ = fs::remove_file(&script_path);

    // Fail hard for critical packages that handle bootloading and the kernel.
    // For the rest, a failed scriptlet is acceptable, and we'll run a manual
    // `mkinitcpio -P` at the very end to ensure everything is linked.
    if let Err(error) = result {
        if pkg.name == "linux"
            || pkg.name == "linux-cachyos"
            || pkg.name == "grub"
            || pkg.name == "mkinitcpio"
        {
            return Err(format!(
                "Critical scriptlet failed for {} ({}): {}",
                pkg.name, phase, error
            ));
        } else {
            eprintln!(
                "   ! {} {} scriptlet failed (continuing): {}",
                pkg.name, phase, error
            );
        }
    }
    Ok(())
}

/// Commands that rebuild the caches Arch packages normally maintain with
/// `libalpm` PostTransaction hooks. citstrap extracts package archives
/// directly, so those hooks never run; without these caches GLib/GTK apps such
/// as xdg-desktop-portal and at-spi abort at login with
/// "No GSettings schemas are installed on the system".
fn package_cache_commands() -> Vec<&'static str> {
    vec![
        "if command -v glib-compile-schemas >/dev/null 2>&1 && [ -d /usr/share/glib-2.0/schemas ]; then glib-compile-schemas /usr/share/glib-2.0/schemas; fi",
        "if command -v update-mime-database >/dev/null 2>&1 && [ -d /usr/share/mime ]; then update-mime-database /usr/share/mime; fi",
        "if command -v update-desktop-database >/dev/null 2>&1 && [ -d /usr/share/applications ]; then update-desktop-database --quiet /usr/share/applications; fi",
        "if command -v gdk-pixbuf-query-loaders >/dev/null 2>&1; then gdk-pixbuf-query-loaders --update-cache; fi",
        "if command -v gio-querymodules >/dev/null 2>&1 && [ -d /usr/lib/gio/modules ]; then gio-querymodules /usr/lib/gio/modules; fi",
        "if command -v gtk-query-immodules-3.0 >/dev/null 2>&1 && [ -d /usr/lib/gtk-3.0/3.0.0/immodules ]; then gtk-query-immodules-3.0 --update-cache; fi",
        "if command -v fc-cache >/dev/null 2>&1; then fc-cache -s; fi",
        "if command -v update-ca-trust >/dev/null 2>&1; then update-ca-trust; fi",
        "if command -v iconvconfig >/dev/null 2>&1; then iconvconfig; fi",
        "if command -v dconf >/dev/null 2>&1 && [ -d /etc/dconf/db ]; then dconf update; fi",
        "if command -v gtk-update-icon-cache >/dev/null 2>&1; then for d in /usr/share/icons/*/; do [ -f \"${d}index.theme\" ] && gtk-update-icon-cache -q -f -t \"$d\" || true; done; fi",
        "if command -v systemd-hwdb >/dev/null 2>&1; then systemd-hwdb --usr update; fi",
        "if command -v journalctl >/dev/null 2>&1; then journalctl --update-catalog; fi",
        "if command -v appstreamcli >/dev/null 2>&1 && { [ -d /usr/share/app-info ] || [ -d /usr/share/swcatalog ]; }; then appstreamcli refresh-cache --force >/dev/null 2>&1 || true; fi",
    ]
}

/// Run the finalisation commands that early-package scriptlets would have run.
pub fn finalize_system(root: &Path, dry_run: bool) -> Result<(), String> {
    chroot(root, "ldconfig", dry_run).map_err(|e| format!("ldconfig failed: {}", e))?;

    let optional = [
        "if command -v locale-gen >/dev/null 2>&1; then locale-gen; fi",
        // Package scriptlets that normally create system users did not run as
        // part of extraction; let systemd replay the shipped sysusers.d entries.
        "if command -v systemd-sysusers >/dev/null 2>&1; then systemd-sysusers; fi",
        "if command -v systemd-tmpfiles >/dev/null 2>&1; then systemd-tmpfiles --create; fi",
    ];
    for command in optional {
        if let Err(error) = chroot(root, command, dry_run) {
            eprintln!("   ! finalize command failed (continuing): {error}");
        }
    }
    for command in package_cache_commands() {
        if let Err(error) = chroot(root, command, dry_run) {
            eprintln!("   ! cache rebuild failed (continuing): {error}");
        }
    }
    Ok(())
}

/// Mount the pseudo filesystems packages and bootloader tools expect.
///
/// Recursive binds are deliberate: `/sys/firmware/efi/efivars` and the
/// `/dev` and `/run` submounts live below the top-level pseudo filesystem
/// and would be invisible inside the chroot with a plain `--bind`.
pub fn mount_virtual_filesystems(root: &Path, dry_run: bool) -> Result<(), String> {
    let mut plan = Vec::new();
    for dir in ["dev", "proc", "sys", "run"] {
        if !dry_run {
            fs::create_dir_all(root.join(dir))
                .map_err(|e| format!("mkdir {}/{}: {}", root.display(), dir, e))?;
        }
        plan.push(vec![
            "mount".to_string(),
            "--rbind".to_string(),
            format!("/{}", dir),
            root.join(dir).to_string_lossy().to_string(),
        ]);
    }
    disk::execute_plan(&plan, dry_run)?;

    // Firmware tools such as `grub-install` and `bootctl` must write Boot####
    // entries, so make sure the shared efivarfs mount is read-write for the
    // installation.
    let live_efivars = Path::new("/sys/firmware/efi/efivars");
    if live_efivars.exists() {
        let efivars = root.join("sys/firmware/efi/efivars");
        if dry_run {
            println!("   $ mount -o remount,rw {}", efivars.display());
        } else if Command::new("mountpoint")
            .arg("-q")
            .arg(&efivars)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
        {
            let _ = Command::new("mount")
                .args(["-o", "remount,rw"])
                .arg(&efivars)
                .status();
        } else {
            let _ = Command::new("mount")
                .args(["-t", "efivarfs", "-o", "rw", "efivarfs"])
                .arg(&efivars)
                .status();
        }
    }
    Ok(())
}

pub fn unmount_virtual_filesystems(root: &Path, dry_run: bool) -> Result<(), String> {
    for dir in ["run", "sys", "proc", "dev"] {
        let path = root.join(dir);
        if !dry_run
            && !Command::new("mountpoint")
                .arg("-q")
                .arg(&path)
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        {
            continue;
        }
        let path = path.to_string_lossy().to_string();
        if disk::execute(
            &["umount".to_string(), "-R".to_string(), path.clone()],
            dry_run,
        )
        .is_err()
        {
            let _ = disk::execute(&["umount".to_string(), "-l".to_string(), path], false);
        }
    }
    Ok(())
}

pub fn chroot(root: &Path, command: &str, dry_run: bool) -> Result<(), String> {
    disk::execute(
        &[
            "chroot".to_string(),
            root.to_string_lossy().to_string(),
            "/bin/bash".to_string(),
            "-c".to_string(),
            command.to_string(),
        ],
        dry_run,
    )
}

fn chroot_with_input(root: &Path, command: &str, input: &str, dry_run: bool) -> Result<(), String> {
    if dry_run {
        println!("   $ chroot {} /bin/bash -c '{}'", root.display(), command);
        return Ok(());
    }
    let mut child = Command::new("chroot")
        .arg(root)
        .args(["/bin/bash", "-c", command])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("chroot {}: {}", root.display(), e))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
        // Dropping the handle sends EOF, which chpasswd needs.
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("command failed in chroot: {}", command))
    }
}

/// Kernel `init=` argument for a non-systemd init system.
pub fn init_kernel_arg(init: &str) -> Option<&'static str> {
    match init {
        "runit" => Some("init=/sbin/runit-init"),
        "openrc" => Some("init=/sbin/openrc-init"),
        "s6" => Some("init=/sbin/s6-svscan"),
        "dinit" => Some("init=/sbin/dinit"),
        _ => None,
    }
}

/// Arch's `/etc/grub.d/10_linux` already emits `root=<device> rw` before
/// `GRUB_CMDLINE_LINUX`, so repeating the plain root UUID there produces a
/// duplicate kernel argument. Keep `root=`/`rw` only when the kernel must
/// override GRUB's root probe (LUKS/LVM mapper roots).
fn grub_cmdline_for_default(cmdline: &str) -> String {
    let tokens: Vec<&str> = cmdline.split_whitespace().collect();
    let overrides_root = tokens
        .iter()
        .any(|token| token.starts_with("cryptdevice=") || token.starts_with("root=/dev/"));
    if overrides_root {
        return tokens.join(" ");
    }
    tokens
        .into_iter()
        .filter(|token| *token != "rw" && !token.starts_with("root="))
        .collect::<Vec<_>>()
        .join(" ")
}

fn configure_grub_cmdline(root: &Path, cmdline: &str, dualboot: bool) -> Result<(), String> {
    let path = root.join("etc/default/grub");
    let cmdline = grub_cmdline_for_default(cmdline);
    let Ok(content) = fs::read_to_string(&path) else {
        eprintln!(
            "   ! /etc/default/grub is missing; boot entry needs `{}`",
            cmdline
        );
        return Ok(());
    };

    // `/boot` is the unencrypted ESP in full-disk layouts; in dual-boot mode it
    // is on the root filesystem and the ESP is mounted at `/boot/efi`.
    let mut lines = Vec::new();
    let mut replaced = false;
    let mut os_prober_set = false;
    let mut distributor_set = false;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("GRUB_CMDLINE_LINUX=") {
            lines.push(format!("GRUB_CMDLINE_LINUX=\"{}\"", cmdline));
            replaced = true;
        } else if trimmed.starts_with("GRUB_DISTRIBUTOR=") {
            // Keep the boot menu branded as CitadelOS even though the GRUB
            // package ships an upstream distributor default.
            lines.push("GRUB_DISTRIBUTOR=\"CitadelOS\"".to_string());
            distributor_set = true;
        } else if dualboot && trimmed.starts_with("GRUB_DISABLE_OS_PROBER=") {
            lines.push("GRUB_DISABLE_OS_PROBER=false".to_string());
            os_prober_set = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if !replaced {
        lines.push(format!("GRUB_CMDLINE_LINUX=\"{}\"", cmdline));
    }
    if !distributor_set {
        lines.push("GRUB_DISTRIBUTOR=\"CitadelOS\"".to_string());
    }
    if dualboot && !os_prober_set {
        lines.push("GRUB_DISABLE_OS_PROBER=false".to_string());
    }
    fs::write(&path, lines.join("\n") + "\n")
        .map_err(|e| format!("cannot update {}: {}", path.display(), e))
}

/// Build the `grub-mkconfig` command.  In dual-boot mode the new root itself
/// is excluded from os-prober's results so GRUB does not list CitadelOS twice.
fn grub_mkconfig_command(cmdline: &str, dualboot: bool) -> String {
    if dualboot {
        if let Some(uuid) = cmdline.split_whitespace().find_map(|argument| {
            argument
                .strip_prefix("root=UUID=")
                .filter(|value| !value.is_empty())
        }) {
            return format!(
                "GRUB_OS_PROBER_SKIP_LIST={} grub-mkconfig -o /boot/grub/grub.cfg",
                shell_single_quote(uuid)
            );
        }
    }
    "grub-mkconfig -o /boot/grub/grub.cfg".to_string()
}

pub fn fstab(root_line: &str, esp_uuid: &str, esp_fs: &str) -> String {
    fstab_at(root_line, esp_uuid, esp_fs, "/boot")
}

/// fstab with the ESP mounted at `mountpoint` (`/boot` for full-disk installs,
/// `/boot/efi` for dual-boot installs sharing an ESP).
pub fn fstab_at(root_line: &str, esp_uuid: &str, esp_fs: &str, mountpoint: &str) -> String {
    let mut out = format!(
        "# /etc/fstab: static file system information\n\
         # <file system> <dir> <type> <options> <dump> <pass>\n\
         {root_line}\n"
    );
    if !esp_uuid.is_empty() {
        out.push_str(&format!(
            "UUID={esp_uuid}\t{mountpoint}\t{esp_fs}\trw,relatime,fmask=0022,dmask=0022,codepage=437,iocharset=ascii,shortname=mixed,utf8,errors=remount-ro\t0 2\n"
        ));
    }
    out
}

fn write_file(root: &Path, rel: &str, content: &str, mode: u32) -> Result<(), String> {
    write_bytes(root, rel, content.as_bytes(), mode)
}

fn write_bytes(root: &Path, rel: &str, content: &[u8], mode: u32) -> Result<(), String> {
    let path = root.join(rel.trim_start_matches('/'));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
    }
    fs::write(&path, content).map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("cannot chmod {}: {}", path.display(), e))?;
    Ok(())
}

fn machine_id() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    if let Ok(mut urandom) = fs::File::open("/dev/urandom") {
        let _ = urandom.read_exact(&mut bytes);
    }
    bytes.iter().map(|byte| format!("{:02x}", byte)).collect()
}

/// Copy the CIT toolchain from the current live system into the target.
///
/// The installer's base packages come from Arch repositories, so `cit` and
/// its companion binaries are not part of the package closure. A fresh
/// install must still end up with a working `cit` command.
pub fn install_cit_tools(root: &Path, dry_run: bool) -> Result<(), String> {
    if dry_run {
        println!("   install cit-installer, setup-desktop, cit, cit-bootstrap, cit-chroot and manual pages");
        return Ok(());
    }
    let current_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("/usr/bin"));
    install_cit_tools_from(root, &current_dir)?;
    if let Ok(entries) = fs::read_dir("/usr/share/man/man1") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !matches!(
                name.as_str(),
                "cit-installer.1"
                    | "setup-desktop.1"
                    | "cit.1"
                    | "cit-bootstrap.1"
                    | "cit-chroot.1"
                    | "cit-mk.1"
            ) {
                continue;
            }
            let destination = root.join("usr/share/man/man1").join(&name);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            fs::copy(entry.path(), &destination).map_err(|e| {
                format!(
                    "cannot copy manual {} to {}: {e}",
                    entry.path().display(),
                    destination.display()
                )
            })?;
        }
    }
    Ok(())
}

fn install_cit_tools_from(root: &Path, source_dir: &Path) -> Result<(), String> {
    for name in [
        "cit-installer",
        "setup-desktop",
        "cit",
        "cit-bootstrap",
        "cit-chroot",
    ] {
        let candidates = [source_dir.join(name), PathBuf::from("/usr/bin").join(name)];
        let Some(source) = candidates.into_iter().find(|path| path.is_file()) else {
            eprintln!("   ! {name} not found next to the installer; skipping");
            continue;
        };
        let destination = root.join("usr/bin").join(name);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        fs::copy(&source, &destination).map_err(|e| {
            format!(
                "cannot copy {} to {}: {e}",
                source.display(),
                destination.display()
            )
        })?;
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("cannot chmod {}: {e}", destination.display()))?;
    }
    Ok(())
}

/// Write the host-level configuration files.
pub fn write_system_config(
    root: &Path,
    config: &SystemConfig,
    root_line: &str,
    esp_uuid: &str,
    cmdline: &str,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        println!("   write /etc/fstab, hostname, hosts, locale, timezone, keymap");
        return Ok(());
    }

    fs::create_dir_all(root.join("etc")).map_err(|e| format!("cannot create /etc: {}", e))?;

    let esp_mount = if config.dualboot {
        "/boot/efi"
    } else {
        "/boot"
    };
    write_file(
        root,
        "/etc/fstab",
        &fstab_at(root_line, esp_uuid, "vfat", esp_mount),
        0o644,
    )?;
    write_file(
        root,
        "/etc/hostname",
        &format!("{}\n", config.hostname),
        0o644,
    )?;
    write_file(
        root,
        "/etc/hosts",
        &format!(
            "127.0.0.1\tlocalhost\n::1\t\tlocalhost\n127.0.1.1\t{hostname}.localdomain\t{hostname}\n",
            hostname = config.hostname
        ),
        0o644,
    )?;
    write_file(
        root,
        "/etc/vconsole.conf",
        &format!("KEYMAP={}\n", config.keymap),
        0o644,
    )?;
    write_file(
        root,
        "/etc/machine-id",
        &format!("{}\n", machine_id()),
        0o444,
    )?;

    // timezone
    let zoneinfo = root.join("usr/share/zoneinfo").join(&config.timezone);
    if zoneinfo.exists() {
        let _ = fs::remove_file(root.join("etc/localtime"));
        symlink(
            format!("/usr/share/zoneinfo/{}", config.timezone),
            root.join("etc/localtime"),
        )
        .map_err(|e| format!("cannot set /etc/localtime: {}", e))?;
    } else {
        eprintln!(
            "   ! timezone '{}' not found in the target; keeping UTC",
            config.timezone
        );
    }
    write_file(
        root,
        "/etc/timezone",
        &format!("{}\n", config.timezone),
        0o644,
    )?;

    // locale
    let locale_gen = root.join("etc/locale.gen");
    if locale_gen.exists() && !config.locale.trim().is_empty() {
        if let Ok(content) = fs::read_to_string(&locale_gen) {
            let mut changed = false;
            let mut lines = Vec::new();
            for line in content.lines() {
                let trimmed = line.trim_start_matches('#').trim();
                if trimmed.starts_with(&config.locale) {
                    lines.push(config.locale.clone() + " UTF-8");
                    changed = true;
                } else {
                    lines.push(line.to_string());
                }
            }
            if changed {
                let _ = fs::write(&locale_gen, lines.join("\n") + "\n");
            }
        }
    }
    write_file(
        root,
        "/etc/locale.conf",
        &format!("LANG={}\n", config.locale),
        0o644,
    )?;

    // Non-systemd inits and encrypted/LVM roots need to be named on the
    // kernel command line, even before the bootloader step.
    configure_grub_cmdline(root, cmdline, config.dualboot)?;

    // Keep DNS available inside the chroot while the bootloader runs.
    if let Ok(resolv) = fs::read_to_string("/etc/resolv.conf") {
        let _ = write_file(root, "/etc/resolv.conf", &resolv, 0o644);
    }

    // A minimal, usable sudoers policy.
    if root.join("etc/sudoers").exists() {
        write_file(
            root,
            "/etc/sudoers.d/10-wheel",
            "%wheel ALL=(ALL:ALL) ALL\n",
            0o440,
        )?;
    }

    // Brand the installed system as CitadelOS instead of leaving the
    // identity of the upstream packages it was assembled from.
    write_file(root, "/usr/lib/os-release", CITADEL_OS_RELEASE, 0o644)?;
    write_file(root, "/etc/os-release", CITADEL_OS_RELEASE, 0o644)?;
    write_file(root, "/usr/share/citadel/logo.txt", CITADEL_LOGO, 0o644)?;
    write_bytes(
        root,
        "/usr/share/icons/hicolor/512x512/apps/citadelos-logo.png",
        CITADEL_LOGO_PNG,
        0o644,
    )?;
    write_bytes(
        root,
        "/usr/share/icons/hicolor/64x64/apps/citadelos-logo.png",
        CITADEL_LOGO_64_PNG,
        0o644,
    )?;
    write_bytes(
        root,
        "/usr/share/pixmaps/citadelos-logo.png",
        CITADEL_LOGO_PNG,
        0o644,
    )?;
    write_file(
        root,
        "/etc/fastfetch/config.jsonc",
        CITADEL_FASTFETCH_CONFIG,
        0o644,
    )?;
    write_file(root, "/etc/profile.d/citadel.sh", CITADEL_PROFILE_D, 0o644)?;

    // Give the installed system the same public repository set as the live
    // image. Multi-distro sources belong here, not in an image build spec.
    write_file(root, "/etc/cit.conf", CITADEL_CIT_CONF, 0o644)?;
    write_file(root, "/root/.cit.conf", CITADEL_CIT_CONF, 0o600)?;

    Ok(())
}

/// Create users and set passwords.
pub fn create_users(root: &Path, config: &SystemConfig, dry_run: bool) -> Result<(), String> {
    if !valid_username(&config.username) {
        return Err(format!(
            "invalid username '{}' (use lowercase letters, digits, '_' and '-')",
            config.username
        ));
    }

    if dry_run {
        println!(
            "   create user {} and set root/user passwords",
            config.username
        );
        return Ok(());
    }

    // Ensure standard groups exist before creating the user
    let groups_to_create = ["wheel", "audio", "video", "network", "storage", "users"];
    let group_cmd = groups_to_create
        .iter()
        .map(|g| format!("getent group {} >/dev/null || groupadd {}", g, g))
        .collect::<Vec<_>>()
        .join(" && ");

    chroot(root, &group_cmd, false)?;

    // Now create the user
    chroot(
        root,
        &format!(
            "id -u {user} >/dev/null 2>&1 || useradd -m -G wheel,audio,video,network,storage -s /bin/bash {user}",
            user = config.username
        ),
        false,
    )?;

    let root_password = config.root_password.replace(['\n', '\r'], "");
    let user_password = config.user_password.replace(['\n', '\r'], "");
    chroot_with_input(
        root,
        "chpasswd",
        &format!("root:{}\n", root_password),
        false,
    )?;
    chroot_with_input(
        root,
        "chpasswd",
        &format!("{}:{}\n", config.username, user_password),
        false,
    )?;

    let user_conf = root.join("home").join(&config.username).join(".cit.conf");
    if let Some(parent) = user_conf.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
    }
    fs::write(&user_conf, CITADEL_CIT_CONF)
        .map_err(|e| format!("cannot write {}: {}", user_conf.display(), e))?;
    fs::set_permissions(&user_conf, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot chmod {}: {}", user_conf.display(), e))?;
    chroot(
        root,
        &format!("chown {0}:{0} /home/{0}/.cit.conf", config.username),
        false,
    )?;

    Ok(())
}

fn valid_username(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first == '_' => {}
        _ => return false,
    }
    name.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Whether a program exists inside the mounted target.
fn target_command(root: &Path, name: &str) -> bool {
    ["usr/bin", "usr/sbin", "bin", "sbin"]
        .iter()
        .any(|dir| root.join(dir).join(name).is_file())
}

/// Whether the target system provides an executable. Used by modules outside
/// this file (for example the Secure Boot step) without exposing the helper.
pub fn target_command_pub(root: &Path, name: &str) -> bool {
    target_command(root, name)
}

/// Merge values into an `KEY=( ... )` array in `/etc/mkinitcpio.conf`.
fn merge_mkinitcpio_array(
    content: &str,
    key: &str,
    values: &[&str],
    before: Option<&str>,
) -> String {
    let mut out = String::new();
    let mut found = false;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if !found && trimmed.starts_with(&format!("{key}=(")) {
            found = true;
            let Some(open) = line.find('(') else {
                out.push_str(line);
                out.push('\n');
                continue;
            };
            let Some(close) = line.rfind(')') else {
                out.push_str(line);
                out.push('\n');
                continue;
            };
            let mut merged: Vec<String> = line[open + 1..close]
                .split_whitespace()
                .map(str::to_string)
                .collect();
            for value in values {
                if merged.iter().any(|entry| entry == value) {
                    continue;
                }
                let position = before
                    .and_then(|marker| merged.iter().position(|entry| entry == marker))
                    .unwrap_or(merged.len());
                merged.insert(position, value.to_string());
            }
            out.push_str(&line[..open + 1]);
            out.push_str(&merged.join(" "));
            out.push_str(&line[close..]);
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Packages that create `/boot/vmlinuz-<pkgbase>` and `/etc/mkinitcpio.d` do so
/// through ALPM hooks. citstrap extracts packages without running pacman hooks,
/// so we reproduce the kernel copy and module index here before building the
/// initramfs and bootloader.
fn find_kernel_image(root: &Path, kernel: &str) -> Option<PathBuf> {
    let mut fallback = Vec::new();
    for base in [root.join("usr/lib/modules"), root.join("lib/modules")] {
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.join("vmlinuz").is_file())
            .collect();
        dirs.sort();
        for dir in dirs {
            let pkgbase = fs::read_to_string(dir.join("pkgbase")).ok();
            if pkgbase.as_deref().map(str::trim) == Some(kernel) {
                return Some(dir.join("vmlinuz"));
            }
            fallback.push(dir.join("vmlinuz"));
        }
    }
    if fallback.len() == 1 {
        fallback.pop()
    } else {
        None
    }
}

fn module_versions(root: &Path) -> Vec<String> {
    let mut versions = std::collections::BTreeSet::new();
    for base in [root.join("usr/lib/modules"), root.join("lib/modules")] {
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().join("kernel").is_dir() {
                versions.insert(entry.file_name().to_string_lossy().to_string());
            }
        }
    }
    versions.into_iter().collect()
}

fn index_target_modules(root: &Path) -> Result<(), String> {
    let versions = module_versions(root);
    if versions.is_empty() {
        return Err(format!(
            "no kernel module trees found under {}/usr/lib/modules",
            root.display()
        ));
    }
    for version in versions {
        let output = Command::new("depmod")
            .arg("-b")
            .arg(root)
            .arg("-a")
            .arg(&version)
            .output()
            .map_err(|e| format!("cannot run depmod: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "depmod failed for kernel modules {}: {}",
                version,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        println!("   indexed kernel modules {version}");
    }
    Ok(())
}

fn install_kernel_image(root: &Path, kernel: &str) -> Result<(), String> {
    let destination = root.join("boot").join(format!("vmlinuz-{kernel}"));
    if let Some(source) = find_kernel_image(root, kernel) {
        fs::create_dir_all(root.join("boot"))
            .map_err(|e| format!("cannot create {}: {e}", root.join("boot").display()))?;
        fs::copy(&source, &destination).map_err(|e| {
            format!(
                "cannot copy kernel {} to {}: {e}",
                source.display(),
                destination.display()
            )
        })?;
        let _ = fs::set_permissions(&destination, fs::Permissions::from_mode(0o644));
        println!("   installed kernel image /boot/vmlinuz-{kernel}");
        Ok(())
    } else if destination.is_file() {
        Ok(())
    } else {
        Err(format!(
            "no kernel image found for '{}' under /usr/lib/modules (expected vmlinuz + pkgbase)",
            kernel
        ))
    }
}

/// Configure the initramfs for the chosen root filesystem, encryption and LVM,
/// then rebuild it.
pub fn generate_initramfs(
    root: &Path,
    root_fs: &str,
    kernel: &str,
    encrypted: bool,
    lvm: bool,
    key_file: Option<&Path>,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        println!(
            "   configure initramfs (fs={root_fs}, encrypted={encrypted}, lvm={lvm}, keyfile={})",
            key_file.is_some()
        );
        return Ok(());
    }

    install_kernel_image(root, kernel)?;
    index_target_modules(root)?;

    let has_dracut = target_command(root, "dracut");
    let has_mkinitcpio = target_command(root, "mkinitcpio");
    if !has_dracut && !has_mkinitcpio {
        return Err(
            "the target has neither dracut nor mkinitcpio; add one of them to the package set"
                .to_string(),
        );
    }

    // A key-file LUKS install has to carry the key inside the initramfs.
    if let Some(key) = key_file {
        let destination = root.join("crypto_keyfile.bin");
        fs::copy(key, &destination).map_err(|e| {
            format!(
                "cannot copy LUKS key {} to {}: {e}",
                key.display(),
                destination.display()
            )
        })?;
        let _ = fs::set_permissions(&destination, fs::Permissions::from_mode(0o600));
    }

    // 1. Prepare dracut config.
    let dracut_conf_dir = root.join("etc/dracut.conf.d");
    let _ = fs::create_dir_all(&dracut_conf_dir);
    let _ = fs::write(
        dracut_conf_dir.join("10-virtio.conf"),
        "add_drivers+=\" virtio_blk virtio_pci virtio_net \"\n",
    );

    let mut dracut_conf = String::new();
    let mut dracut_modules = Vec::new();
    if encrypted {
        dracut_modules.push("crypt");
    }
    if lvm {
        dracut_modules.push("lvm");
    }
    if root_fs == "btrfs" {
        dracut_modules.push("btrfs");
    }
    if !dracut_modules.is_empty() {
        dracut_conf.push_str(&format!(
            "add_dracutmodules+=\" {} \"\n",
            dracut_modules.join(" ")
        ));
    }
    if key_file.is_some() {
        dracut_conf.push_str("install_items+=\" /crypto_keyfile.bin \"\n");
    }
    if !dracut_conf.is_empty() {
        let _ = fs::write(dracut_conf_dir.join("10-storage.conf"), dracut_conf);
    }

    // 2. Prepare mkinitcpio config as well, so a dracut fallback or a later
    //    rebuild in the installed system still knows about the root layout.
    let conf_path = root.join("etc/mkinitcpio.conf");
    if let Ok(content) = fs::read_to_string(&conf_path) {
        let mut updated = merge_mkinitcpio_array(
            &content,
            "MODULES",
            &["virtio_blk", "virtio_pci", "virtio_net"],
            None,
        );
        let mut modules: Vec<&str> = Vec::new();
        if root_fs == "btrfs" {
            modules.push("btrfs");
        }
        if !modules.is_empty() {
            updated = merge_mkinitcpio_array(&updated, "MODULES", &modules, None);
        }
        let mut hooks: Vec<&str> = Vec::new();
        if encrypted {
            hooks.push("encrypt");
        }
        if lvm {
            hooks.push("lvm2");
        }
        if !hooks.is_empty() {
            updated = merge_mkinitcpio_array(&updated, "HOOKS", &hooks, Some("filesystems"));
        }
        if key_file.is_some() {
            updated = merge_mkinitcpio_array(&updated, "FILES", &["/crypto_keyfile.bin"], None);
        }
        let _ = fs::write(&conf_path, updated);
    }

    // 3. Prefer mkinitcpio: Arch's kernel presets, the bootloader menu and
    //    the generated initramfs names all agree on /boot/initramfs-<kernel>.img.
    let mut mkinitcpio_error: Option<String> = None;
    if has_mkinitcpio {
        let preset_dir = root.join("etc/mkinitcpio.d");
        let _ = fs::create_dir_all(&preset_dir);
        let k = kernel;
        let preset_path = preset_dir.join(format!("{}.preset", k));
        fs::write(&preset_path, mkinitcpio_preset(k))
            .map_err(|e| format!("cannot write {}: {e}", preset_path.display()))?;
        let image = root.join(format!("boot/initramfs-{k}.img"));
        let _ = fs::remove_file(&image);
        match chroot(root, "mkinitcpio -P", false) {
            Ok(()) if image.is_file() => {
                println!(
                    "   {} mkinitcpio generated initramfs successfully.",
                    "✓".green()
                );
                return Ok(());
            }
            Ok(()) => {
                mkinitcpio_error = Some(format!(
                    "mkinitcpio did not produce {}; check /etc/mkinitcpio.conf and the '{}' preset",
                    image.display(),
                    k
                ));
            }
            Err(error) => {
                mkinitcpio_error = Some(format!("mkinitcpio failed: {error}"));
            }
        }
        if let Some(error) = &mkinitcpio_error {
            if has_dracut {
                println!("   {} {}; falling back to dracut...", "!".yellow(), error);
            }
        }
    }

    // 4. Fall back to dracut when mkinitcpio is unavailable or failed.
    if has_dracut {
        println!("   Running dracut...");
        match chroot(root, "dracut --regenerate-all -f", false) {
            Ok(()) => {
                println!(
                    "   {} dracut generated initramfs successfully.",
                    "✓".green()
                );
                return Ok(());
            }
            Err(error) => {
                println!("   {} dracut failed ({})", "!".yellow(), error);
            }
        }
    }

    match mkinitcpio_error {
        Some(error) => Err(error),
        None => Err(
            "the target has neither dracut nor mkinitcpio; add one of them to the package set"
                .to_string(),
        ),
    }
}

fn mkinitcpio_preset(kernel: &str) -> String {
    format!(
        "ALL_config=\"/etc/mkinitcpio.conf\"
ALL_kver=\"/boot/vmlinuz-{kernel}\"
PRESETS=('default')
default_config=\"/etc/mkinitcpio.conf\"
default_image=\"/boot/initramfs-{kernel}.img\"
"
    )
}

/// Locate the EFI loader shipped by `systemd`/`egummiboot`. Artix renames the
/// systemd-boot binary to `ebootx64.efi`, so do not assume one name.
fn find_systemd_boot_loader(root: &Path) -> Option<PathBuf> {
    let directory = root.join("usr/lib/systemd/boot/efi");
    let preferred = ["systemd-bootx64.efi", "ebootx64.efi"];
    for name in preferred {
        let path = directory.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    let entries = fs::read_dir(&directory).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with("bootx64.efi") && !name.ends_with(".stub"))
        })
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

fn install_systemd_boot(
    root: &Path,
    config: &SystemConfig,
    cmdline: &str,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        println!(
            "   $ chroot {} bootctl --esp-path=/boot install",
            root.display()
        );
    } else {
        // Prefer a real firmware entry, but a chroot without efivarfs must
        // still produce a bootable ESP via the removable-media fallback path.
        if let Err(error) = chroot(root, "bootctl --esp-path=/boot install", false) {
            println!(
                "   {} bootctl could not write EFI variables ({}), retrying without them",
                "!".yellow(),
                error
            );
            if let Err(error) = chroot(
                root,
                "bootctl --esp-path=/boot --variables=no install",
                false,
            ) {
                println!("   {} bootctl install failed: {}", "!".yellow(), error);
            }
        }

        let loader_target = root.join("boot/EFI/systemd/systemd-bootx64.efi");
        let fallback_target = root.join("boot/EFI/BOOT/BOOTX64.EFI");
        if !loader_target.is_file() {
            let source = find_systemd_boot_loader(root).ok_or_else(|| {
                "the target has no systemd-boot/egummiboot EFI loader; add `systemd` or `egummiboot` to the package set"
                    .to_string()
            })?;
            if let Some(parent) = loader_target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::copy(&source, &loader_target).map_err(|e| {
                format!(
                    "cannot copy {} to {}: {e}",
                    source.display(),
                    loader_target.display()
                )
            })?;
        }
        if !fallback_target.is_file() {
            if let Some(parent) = fallback_target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::copy(&loader_target, &fallback_target).map_err(|e| {
                format!(
                    "cannot copy {} to {}: {e}",
                    loader_target.display(),
                    fallback_target.display()
                )
            })?;
        }
    }

    let loader_conf = "default citadelos\ntimeout 4\neditor no\n";
    let entry = format!(
        "title CitadelOS\nlinux /vmlinuz-{}\ninitrd /initramfs-{}.img\noptions {}\n",
        config.kernel, config.kernel, cmdline
    );
    let loader_dir = root.join("boot/loader");
    let entry_path = loader_dir.join("entries/citadelos.conf");
    if !dry_run {
        fs::create_dir_all(entry_path.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(loader_dir.join("loader.conf"), loader_conf).map_err(|e| e.to_string())?;
        fs::write(&entry_path, entry).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn install_bootloader(
    root: &Path,
    layout: &Layout,
    config: &SystemConfig,
    bootloader: &str,
    cmdline: &str,
    dry_run: bool,
) -> Result<(), String> {
    if bootloader == "grub" && layout.disk.is_empty() {
        return Err(
            "GRUB needs the target disk; pass --disk (or record it with cit-bootstrap), or use --bootloader systemd-boot/refind"
                .to_string(),
        );
    }
    if !dry_run {
        let tools: &[&str] = match bootloader {
            "refind" => &["refind-install"],
            "systemd-boot" => &["bootctl"],
            _ => &["grub-install", "grub-mkconfig"],
        };
        for tool in tools {
            if !target_command(root, tool) {
                return Err(format!(
                    "the target does not contain `{}`; the '{}' package was not installed",
                    tool,
                    match *tool {
                        "grub-install" | "grub-mkconfig" => "grub",
                        "bootctl" => "systemd or egummiboot",
                        "refind-install" => "refind",
                        other => other,
                    }
                ));
            }
        }
    }

    match bootloader {
        "refind" => {
            chroot(root, "refind-install", dry_run)?;
            // refind_linux.conf lives next to the kernel, which is the ESP
            // root mounted at /boot, so initrd paths are relative to it.
            let conf = format!(
                "\"CitadelOS\" \"{} add_efi_memmap initrd=/initramfs-{}.img\"",
                cmdline, config.kernel
            );
            let conf_path = root.join("boot/refind_linux.conf");
            if !dry_run {
                fs::write(&conf_path, conf + "\n").map_err(|e| e.to_string())?;
            }
        }
        "systemd-boot" => {
            install_systemd_boot(root, config, cmdline, dry_run)?;
        }
        _ => {
            configure_grub_cmdline(root, cmdline, config.dualboot)?;
            // Default to GRUB
            match config.firmware {
                Firmware::Uefi => {
                    // If we're in manual partition mode, the disk is the partition itself.
                    // We need to figure out the parent disk (e.g., /dev/sda for /dev/sda3).
                    let disk = if layout.esp == "/dev/null" {
                        // Extract the parent disk from the root partition
                        let root_part = &layout.root;
                        let parent = root_part.trim_end_matches(|c: char| c.is_ascii_digit());
                        if parent.ends_with('p') {
                            parent.trim_end_matches('p').to_string()
                        } else {
                            parent.to_string()
                        }
                    } else {
                        layout.disk.clone()
                    };
                    let efi_directory = if config.dualboot {
                        "/boot/efi"
                    } else {
                        "/boot"
                    };
                    if config.dualboot && !dry_run {
                        fs::create_dir_all(root.join("boot/efi")).map_err(|e| {
                            format!("cannot create {}: {e}", root.join("boot/efi").display())
                        })?;
                    }
                    chroot(
                        root,
                        &format!(
                            "grub-install --target=x86_64-efi --efi-directory={efi_directory} --bootloader-id=CitadelOS --recheck {}",
                            shell_single_quote(&disk)
                        ),
                        dry_run,
                    )?
                }
                Firmware::Bios => chroot(
                    root,
                    &format!(
                        "grub-install --target=i386-pc --recheck {}",
                        shell_single_quote(&layout.disk)
                    ),
                    dry_run,
                )?,
            }
            chroot(
                root,
                &grub_mkconfig_command(cmdline, config.dualboot),
                dry_run,
            )?;
        }
    }
    Ok(())
}

/// Enable the base services for the target's init system.
///
/// systemd units are linked into `multi-user.target.wants` (template units
/// such as `getty@tty1` are instantiated from their `name@.service` template).
/// runit services are linked into `runsvdir/default`, preserving the legacy
/// installer path for non-systemd specs.
pub fn enable_services(
    root: &Path,
    config: &SystemConfig,
    extra: &[String],
    dry_run: bool,
) -> Result<(), String> {
    let mut services = vec!["NetworkManager".to_string()];
    for service in extra {
        if !services.iter().any(|s| s == service) {
            services.push(service.clone());
        }
    }

    if config.init == "systemd" {
        if dry_run {
            println!("   enable systemd services: {}", services.join(", "));
            return Ok(());
        }
        let wants = root.join("etc/systemd/system/multi-user.target.wants");
        fs::create_dir_all(&wants)
            .map_err(|e| format!("cannot create {}: {}", wants.display(), e))?;
        for service in &services {
            let name = if service.ends_with(".service")
                || service.ends_with(".target")
                || service.ends_with(".socket")
                || service.ends_with(".timer")
                || service.ends_with(".path")
            {
                service.clone()
            } else {
                format!("{service}.service")
            };
            let template = name
                .strip_suffix(".service")
                .and_then(|stem| {
                    stem.split_once('@')
                        .map(|(prefix, _)| format!("{prefix}@.service"))
                })
                .unwrap_or_else(|| name.clone());
            let candidates = [
                root.join("etc/systemd/system").join(&name),
                root.join("usr/lib/systemd/system").join(&name),
                root.join("etc/systemd/system").join(&template),
                root.join("usr/lib/systemd/system").join(&template),
            ];
            let Some(source) = candidates.into_iter().find(|path| path.is_file()) else {
                eprintln!(
                    "   ! systemd unit '{}' is not provided by any package",
                    name
                );
                continue;
            };
            let link = wants.join(&name);
            let target = source
                .strip_prefix(root)
                .map(|path| Path::new("/").join(path))
                .unwrap_or(source);
            if let Ok(existing) = fs::read_link(&link) {
                if existing == target {
                    continue;
                }
            }
            if fs::symlink_metadata(&link).is_ok() {
                fs::remove_file(&link)
                    .map_err(|e| format!("cannot replace {}: {}", link.display(), e))?;
            }
            symlink(&target, &link).map_err(|e| format!("cannot enable {}: {}", name, e))?;
        }
        return Ok(());
    }

    if config.init != "runit" {
        return Ok(());
    }

    // dbus-runit and elogind-runit ship their own `runsvdir/default`
    // symlinks. Only NetworkManager has to be enabled explicitly (two links
    // for elogind would run the same service twice).
    let default_dir = root.join("etc/runit/runsvdir/default");
    if dry_run {
        println!("   enable runit services: {}", services.join(", "));
        return Ok(());
    }
    fs::create_dir_all(&default_dir)
        .map_err(|e| format!("cannot create {}: {}", default_dir.display(), e))?;

    for service in &services {
        let direct = root.join("etc/runit/sv").join(service);
        let source = if direct.is_dir() {
            direct
        } else if service.starts_with("agetty-") {
            let generic = root.join("etc/runit/sv/agetty-generic");
            if generic.is_dir() {
                generic
            } else {
                eprintln!(
                    "   ! runit service '{}' is not provided by any package",
                    service
                );
                continue;
            }
        } else {
            eprintln!(
                "   ! runit service '{}' is not provided by any package",
                service
            );
            continue;
        };
        let link = default_dir.join(service);
        let _ = fs::remove_file(&link);
        let target = source
            .strip_prefix(root)
            .map(|path| format!("/{}", path.display()))
            .unwrap_or_else(|_| format!("/etc/runit/sv/{}", service));
        symlink(&target, &link).map_err(|e| format!("cannot enable {}: {}", service, e))?;
    }
    Ok(())
}

pub fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn download_batch(
    batch: &[(Package, PathBuf, String)],
    cache: &Path,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        for (_, _, url) in batch {
            println!("   would download {}", url);
        }
        return Ok(());
    }

    fs::create_dir_all(cache)
        .map_err(|e| format!("cannot create cache {}: {}", cache.display(), e))?;

    use rayon::prelude::*;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(8)
        .build()
        .unwrap();

    let failures: Vec<String> = pool.install(|| {
        batch
            .par_iter()
            .filter_map(|(pkg, _, url)| {
                // Reconstruct the path inside the new cache dir
                let filename = pkg
                    .filename
                    .clone()
                    .unwrap_or_else(|| format!("{}-{}.pkg.tar.zst", pkg.name, pkg.version));
                let path = cache.join(filename);

                if path.exists() {
                    return None; // Already downloaded
                }
                // We don't print "fetching" here to keep the output clean; the caller handles the visual feedback.
                crate::fetch::download_file(url, &path.to_string_lossy(), &pkg.name).err()
            })
            .collect()
    });

    if !failures.is_empty() {
        return Err(format!(
            "failed to download some packages:\n  {}",
            failures.join("\n  ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_cit_toolchain_into_target() {
        let root = temp_root("cit-tools-root");
        let source = temp_root("cit-tools-src");
        for name in [
            "cit-installer",
            "setup-desktop",
            "cit",
            "cit-bootstrap",
            "cit-chroot",
        ] {
            fs::write(source.join(name), name).unwrap();
        }
        install_cit_tools_from(&root, &source).unwrap();
        for name in [
            "cit-installer",
            "setup-desktop",
            "cit",
            "cit-bootstrap",
            "cit-chroot",
        ] {
            let installed = root.join("usr/bin").join(name);
            assert_eq!(fs::read_to_string(&installed).unwrap(), name);
            assert_ne!(
                fs::metadata(&installed).unwrap().permissions().mode() & 0o777,
                0
            );
        }
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&source);
    }

    #[test]
    fn finalize_rebuilds_arch_package_caches() {
        let commands = package_cache_commands().join("\n");
        for tool in [
            "glib-compile-schemas",
            "update-mime-database",
            "update-desktop-database",
            "gdk-pixbuf-query-loaders",
            "gio-querymodules",
            "gtk-query-immodules-3.0",
            "fc-cache",
            "update-ca-trust",
            "iconvconfig",
            "gtk-update-icon-cache",
            "systemd-hwdb",
            "journalctl --update-catalog",
        ] {
            assert!(commands.contains(tool), "missing cache rebuild for {tool}");
        }
    }

    #[test]
    fn copies_kernel_from_modules_tree_when_boot_image_is_missing() {
        let root = temp_root("kernel-image");
        let modules = root.join("usr/lib/modules/6.1-test");
        fs::create_dir_all(&modules).unwrap();
        fs::write(modules.join("pkgbase"), "linux\n").unwrap();
        fs::write(modules.join("vmlinuz"), b"kernel").unwrap();

        install_kernel_image(&root, "linux").unwrap();
        let copied = root.join("boot/vmlinuz-linux");
        assert_eq!(fs::read(&copied).unwrap(), b"kernel");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mkinitcpio_preset_selects_the_default_image() {
        let preset = mkinitcpio_preset("linux");
        assert!(preset.contains("PRESETS=('default')"));
        assert!(preset.contains("ALL_kver=\"/boot/vmlinuz-linux\""));
        assert!(preset.contains("default_image=\"/boot/initramfs-linux.img\""));
    }

    #[test]
    fn mkinitcpio_hooks_are_inserted_before_filesystems() {
        let content = "HOOKS=(base udev autodetect modconf block filesystems keyboard fsck)\n";
        let updated =
            merge_mkinitcpio_array(content, "HOOKS", &["encrypt", "lvm2"], Some("filesystems"));
        assert!(updated.contains("block encrypt lvm2 filesystems"));
        assert!(updated.contains("base udev"));
    }

    #[test]
    fn mkinitcpio_arrays_do_not_duplicate_entries() {
        let content = "MODULES=(btrfs virtio_blk)\n";
        let updated = merge_mkinitcpio_array(content, "MODULES", &["btrfs", "virtio_pci"], None);
        assert_eq!(updated.matches("btrfs").count(), 1);
        assert!(updated.contains("virtio_blk virtio_pci"));
    }

    #[test]
    fn fstab_uses_uuids_and_esp_options() {
        let text = fstab(
            "UUID=root-uuid\t/\text4\trw,relatime\t0 1",
            "esp-uuid",
            "vfat",
        );
        assert!(text.contains("UUID=root-uuid\t/\text4\trw,relatime\t0 1"));
        assert!(text.contains("UUID=esp-uuid\t/boot\tvfat"));
        assert!(text.contains("errors=remount-ro"));
    }

    #[test]
    fn dualboot_fstab_mounts_the_esp_at_boot_efi() {
        let text = fstab_at(
            "UUID=root-uuid\t/\text4\trw,relatime\t0 1",
            "esp-uuid",
            "vfat",
            "/boot/efi",
        );
        assert!(text.contains("UUID=esp-uuid\t/boot/efi\tvfat"));
        assert!(!text.contains("\t/boot\tvfat"));
    }

    #[test]
    fn dualboot_grub_enables_os_prober() {
        let root = temp_root("grub-dualboot");
        fs::create_dir_all(root.join("etc/default")).unwrap();
        fs::write(
            root.join("etc/default/grub"),
            "GRUB_DEFAULT=0\nGRUB_DISABLE_OS_PROBER=true\nGRUB_CMDLINE_LINUX=\"\"\n",
        )
        .unwrap();
        configure_grub_cmdline(&root, "root=UUID=x rw", true).unwrap();
        let text = fs::read_to_string(root.join("etc/default/grub")).unwrap();
        assert!(text.contains("GRUB_DISABLE_OS_PROBER=false"));
        assert!(!text.contains("GRUB_DISABLE_OS_PROBER=true"));
        // 10_linux appends root=<device> rw itself; plain UUIDs are not repeated.
        assert!(text.contains("GRUB_CMDLINE_LINUX=\"\""));
        assert!(!text.contains("root=UUID=x"));
        assert!(text.contains("GRUB_DISTRIBUTOR=\"CitadelOS\""));
        assert_eq!(
            grub_mkconfig_command("root=UUID=x rw", true),
            "GRUB_OS_PROBER_SKIP_LIST='x' grub-mkconfig -o /boot/grub/grub.cfg"
        );
        let _ = fs::remove_dir_all(&root);

        let root = temp_root("grub-single");
        fs::create_dir_all(root.join("etc/default")).unwrap();
        fs::write(
            root.join("etc/default/grub"),
            "GRUB_DEFAULT=0\nGRUB_CMDLINE_LINUX=\"\"\n",
        )
        .unwrap();
        configure_grub_cmdline(&root, "root=UUID=x rw", false).unwrap();
        let text = fs::read_to_string(root.join("etc/default/grub")).unwrap();
        assert!(!text.contains("GRUB_DISABLE_OS_PROBER"));
        assert!(text.contains("GRUB_CMDLINE_LINUX=\"\""));
        assert!(text.contains("GRUB_DISTRIBUTOR=\"CitadelOS\""));
        assert_eq!(
            grub_mkconfig_command("root=UUID=x rw", false),
            "grub-mkconfig -o /boot/grub/grub.cfg"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn grub_cmdline_keeps_mapper_root_override() {
        assert_eq!(
            grub_cmdline_for_default(
                "cryptdevice=UUID=x:citadel_crypt root=/dev/mapper/citadel_crypt rw"
            ),
            "cryptdevice=UUID=x:citadel_crypt root=/dev/mapper/citadel_crypt rw"
        );
        assert_eq!(
            grub_cmdline_for_default("root=UUID=x rw rootflags=subvol=@ init=/sbin/runit-init"),
            "rootflags=subvol=@ init=/sbin/runit-init"
        );
    }

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("citstrap-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn finds_artix_eboot_loader_name() {
        let root = temp_root("eboot");
        let dir = root.join("usr/lib/systemd/boot/efi");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ebootx64.efi"), b"loader").unwrap();
        fs::write(dir.join("linuxx64.efi.stub"), b"stub").unwrap();
        let found = find_systemd_boot_loader(&root).unwrap();
        assert_eq!(found.file_name().unwrap(), "ebootx64.efi");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prefers_the_standard_systemd_boot_name() {
        let root = temp_root("systemdboot");
        let dir = root.join("usr/lib/systemd/boot/efi");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ebootx64.efi"), b"eboot").unwrap();
        fs::write(dir.join("systemd-bootx64.efi"), b"systemd").unwrap();
        let found = find_systemd_boot_loader(&root).unwrap();
        assert_eq!(found.file_name().unwrap(), "systemd-bootx64.efi");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn writes_etc_and_sets_the_init_kernel_argument() {
        let root = temp_root("etc");
        fs::create_dir_all(root.join("etc/default")).unwrap();
        fs::create_dir_all(root.join("usr/share/zoneinfo")).unwrap();
        fs::create_dir_all(root.join("etc/sudoers.d")).unwrap();
        fs::write(root.join("etc/sudoers"), "").unwrap();
        fs::write(
            root.join("etc/default/grub"),
            "GRUB_DEFAULT=0\nGRUB_CMDLINE_LINUX=\"\"\n",
        )
        .unwrap();
        fs::write(
            root.join("etc/locale.gen"),
            "#en_US.UTF-8 UTF-8\n#de_DE.UTF-8 UTF-8\n",
        )
        .unwrap();
        fs::write(root.join("usr/share/zoneinfo/UTC"), "").unwrap();

        let config = SystemConfig {
            hostname: "citadel".into(),
            username: "cit".into(),
            root_password: "x".into(),
            user_password: "x".into(),
            timezone: "UTC".into(),
            locale: "en_US.UTF-8".into(),
            keymap: "us".into(),
            init: "runit".into(),
            root_fs: "ext4".into(),
            kernel: "linux".into(),
            firmware: Firmware::Bios,
            dualboot: false,
        };

        write_system_config(
            &root,
            &config,
            "UUID=root-uuid\t/\text4\trw,relatime\t0 1",
            "esp-uuid",
            "root=UUID=root-uuid rw init=/sbin/runit-init",
            false,
        )
        .unwrap();

        let fstab = fs::read_to_string(root.join("etc/fstab")).unwrap();
        assert!(fstab.contains("UUID=root-uuid\t/\text4"));
        assert_eq!(
            fs::read_to_string(root.join("etc/hostname")).unwrap(),
            "citadel\n"
        );
        assert!(fs::read_to_string(root.join("etc/locale.gen"))
            .unwrap()
            .contains("en_US.UTF-8 UTF-8"));
        assert!(fs::read_to_string(root.join("etc/default/grub"))
            .unwrap()
            .contains("init=/sbin/runit-init"));
        assert!(root.join("etc/sudoers.d/10-wheel").exists());
        assert_eq!(
            fs::read_link(root.join("etc/localtime")).unwrap(),
            PathBuf::from("/usr/share/zoneinfo/UTC")
        );

        for release in ["etc/os-release", "usr/lib/os-release"] {
            let text = fs::read_to_string(root.join(release)).unwrap();
            assert!(text.contains("NAME=\"CitadelOS\""));
            assert!(text.contains("PRETTY_NAME=\"CitadelOS 0.1\""));
            assert!(text.contains("ID=citadelos"));
            assert!(text.contains("LOGO=\"citadelos-logo\""));
            assert!(!text.contains("Artix"));
        }
        assert!(root.join("usr/share/citadel/logo.txt").is_file());
        assert!(root
            .join("usr/share/icons/hicolor/512x512/apps/citadelos-logo.png")
            .is_file());
        assert!(root
            .join("usr/share/icons/hicolor/64x64/apps/citadelos-logo.png")
            .is_file());
        assert!(root.join("usr/share/pixmaps/citadelos-logo.png").is_file());
        assert!(fs::read_to_string(root.join("etc/fastfetch/config.jsonc"))
            .unwrap()
            .contains("/usr/share/citadel/logo.txt"));
        assert!(fs::read_to_string(root.join("etc/profile.d/citadel.sh"))
            .unwrap()
            .contains("fastfetch"));
        assert!(fs::read_to_string(root.join("etc/cit.conf"))
            .unwrap()
            .contains("[arch/core]"));
        assert!(root.join("root/.cit.conf").is_file());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn non_systemd_inits_get_a_kernel_argument() {
        assert_eq!(init_kernel_arg("runit"), Some("init=/sbin/runit-init"));
        assert_eq!(init_kernel_arg("openrc"), Some("init=/sbin/openrc-init"));
        assert_eq!(init_kernel_arg("systemd"), None);
    }

    #[test]
    fn shell_quoting_escapes_single_quotes() {
        assert_eq!(shell_single_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn usernames_are_restricted() {
        assert!(valid_username("cit"));
        assert!(valid_username("_service"));
        assert!(!valid_username("Root"));
        assert!(!valid_username("-bad"));
        assert!(!valid_username("has space"));
    }

    #[test]
    fn guessed_arch_filename_keeps_epoch() {
        let pkg = Package {
            name: "grub".to_string(),
            version: "2:2.16-1".to_string(),
            repo: "artix/system".to_string(),
            size: None,
            license: None,
            dependencies: vec![],
            provides: vec![],
            filename: None,
            sha256: None,
            groups: Vec::new(),
            conflicts: Vec::new(),
        };
        assert_eq!(
            guess_filename(&pkg),
            format!("grub-2:2.16-1-{}.pkg.tar.zst", crate::arch::arch())
        );
    }
}
