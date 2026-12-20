# CIT — Citadel Package Manager

**One package manager for every Linux distribution.**

CIT installs packages from Arch, Debian, RPM, XBPS and APK repositories,
merges them into the live host filesystem, runs each format's native lifecycle
hooks, and can build packages from source — without depending on the host's
package manager.

Current version: **0.2.0**.

## Features

- Multi-format support: Arch (pacman), Debian (apt), RPM (dnf/yum), XBPS
  (xbps), APK (apk)
- Search packages across all configured repositories
- Install, remove, upgrade and update packages
- Build and install from source: ebuilds, PKGBUILDs, plain source trees, AUR
  and Gentoo by name
- Native package hooks (scriptlets) for every format, with visible output
- Built-in `dpkg` / `pacman` / `apk` / `xbps` / `rpm` compatibility — installs
  native packages on systems with no package manager
- Host-merged installs with per-file ownership tracking and backups
- Automatic rollback and restoration of overwritten host files
- Download verification against repository checksums
- Works on almost every distribution because it does not need a host package
  manager

## Install

### Prebuilt binary

```sh
curl -L https://github.com/spazmatizm-bit/citadelos/releases/latest/download/cit -o cit
chmod +x cit
sudo mv cit /usr/local/bin/
```

### Build from source

Requires Rust 1.82 or newer.

```sh
git clone https://github.com/spazmatizm-bit/cit
cd cit
cargo build --release
sudo install -m 755 target/release/cit /usr/local/bin/cit
sudo install -m 755 target/release/cit-bootstrap /usr/local/bin/cit-bootstrap
sudo install -m 755 target/release/cit-chroot /usr/local/bin/cit-chroot
sudo install -m 755 scripts/cit-installer /usr/local/bin/cit-installer
sudo install -m 755 scripts/setup-desktop /usr/local/bin/setup-desktop
sudo install -Dm644 man/cit.1 /usr/share/man/man1/cit.1
sudo install -Dm644 man/cit-installer.1 /usr/share/man/man1/cit-installer.1
sudo install -Dm644 man/setup-desktop.1 /usr/share/man/man1/setup-desktop.1
sudo install -Dm644 man/cit-bootstrap.1 /usr/share/man/man1/cit-bootstrap.1
sudo install -Dm644 man/cit-chroot.1 /usr/share/man/man1/cit-chroot.1
```

CIT creates `/citadel/` on first run and does not modify the host package
database.

## Quick start

```sh
cit search firefox
cit install firefox
cit list
cit update
cit remove firefox
```

## Commands

| Command | What it does |
|---------|--------------|
| `cit search <pattern>` | Search every configured repository |
| `cit install <package>...` | Install binary packages or package groups |
| `cit remove <package>` | Remove an installed package |
| `cit upgrade <package>` | Upgrade one package |
| `cit update` | Upgrade all installed packages |
| `cit list` | List installed packages |
| `cit count` | Print only the number of installed packages |
| `cit refresh-repos` | Refresh repository metadata caches |
| `cit registry-rebuild` | Rebuild the registry from installed trees |
| `cit doctor` | Check system integrity and report problems |
| `cit news` | Show recent package activity |
| `cit essential` | Manage essential packages |
| `cit build` | Build a `.citpkg` from a directory |
| `cit build-init` | Create a new `.citpkg` template |
| `cit autoremove` | Remove orphaned auto-installed dependencies |
| `cit clean` | Clean package and repository caches |
| `cit fix` | Repair interrupted transactions and stale state |
| `cit generate-conf` | Write a default `~/.cit.conf` |

`cit -x` enables the experimental `sinstall` command. The installer is split
into the separate programs `cit-bootstrap` and `cit-chroot` (see below).

Common flags:

- `-y` / `--noconfirm` — never prompt (`install`, `remove`, `upgrade`,
  `update`, `autoremove`, `sinstall`)
- `-t` / `--tier N` and `--alt` — legacy flags accepted for compatibility and ignored
- `-r` / `--repo NAME` — force a repository
- `--deps none|shallow|full` — dependency mode for `install`
- `cit install` accepts several package names at once and expands package
  groups such as `lxqt`, `xfce4` and `xfce4-goodies`
- `--dry-run` — show what would happen without changing anything (`install`)
- `--force` — remove even when dependency checks fail (`remove`)

`cit count` prints a single integer and nothing else.  The CitadelOS fastfetch
configuration uses it in a `command` module, so the live image reports how many
packages were installed through CIT instead of relying on the host package
database.

## Manual pages

The repository ships man pages under `man/`:

```sh
man ./man/cit.1
man ./man/cit-installer.1
man ./man/setup-desktop.1
man ./man/cit-bootstrap.1
man ./man/cit-chroot.1
man ./man/cit-mk.1
```

## Website

The static CitadelOS website lives under `web/`: `index.html` is the homepage
and `handbook.html` is the Void-style guide. Documentation pages are rendered
to HTML (`readme.html`, `cit-mk.html`, `changelog.html`, `man/*.html`) so they
display with the site theme instead of raw Markdown or roff text. Preview from
the repository root (the ISO download button points at the GitHub release):

```sh
python3 -m http.server 8000
# open http://localhost:8000/web/
# handbook: http://localhost:8000/web/handbook.html
# CIT reference: http://localhost:8000/web/readme.html
```

After changing this README, the changelog, `cit-mk/README.md` or a man page,
regenerate the HTML pages with `python3 web/tools/build_docs.py` (requires
`cmark` and `groff`).

## Installer

The live image ships `cit-installer`, an interactive shell wizard that presents
every choice as a numbered menu: target disk, firmware, installation mode
(erase the disk or dual-boot), storage options, profile, bootloader and system
identity. It then runs the two stages for you:

```sh
sudo cit-installer
```

Use `cit-installer --dry-run` to walk through the menus and print the generated
commands without touching a disk. Select **2) Install alongside an existing OS
(dual-boot)** in the installation mode menu to dual-boot; no flag is needed.

Dual-boot mode keeps every existing partition, reuses the existing ESP at
`/boot/efi` (or creates one from free space), appends the new CitadelOS
partitions in unallocated space with `sfdisk`, and configures GRUB with
`os-prober` so the other OS remains bootable. The wizard also asks whether to
reuse an ESP or existing root partition, and whether to allocate all remaining
space or a custom size. The same choices are available as optional presets for
automation and scripting:

```sh
sudo cit-installer --dualboot --esp /dev/nvme0n1p1 --root-size 30720
sudo cit-installer --dualboot --root-partition /dev/nvme0n1p5
```

Dual-boot UEFI installs require GPT; BIOS installs work on GPT or MBR. They
use GRUB and do not support LUKS2, LVM or Secure Boot enrollment.

## setup-desktop

Installed systems ship `setup-desktop`, a small shell script in the spirit of
Alpine's `setup-desktop` for adding a desktop to an existing system. Run it as
root from a text console or SSH session:

```sh
sudo setup-desktop
```

It presents a numbered menu for the desktop set (LXQt, XFCE4 or Openbox) and
display manager (SDDM or LightDM), installs the packages with
`cit install ... -y --deps full` so they merge into `/`, and enables the display
manager as a systemd service (`systemctl enable sddm.service` or
`lightdm.service`). On legacy runit images it falls back to linking the
service under `/etc/runit/runsvdir/default` and adding the matching
`-runit` companion package. Use `setup-desktop --list` to see the sets and
`setup-desktop --dry-run` to print the exact commands without changing the
system. For a non-interactive install, pass a desktop and `-y`:

```sh
sudo setup-desktop --desktop xfce4 --display-manager lightdm -y
```

Underneath, the installer is split into two standalone executables,
`cit-bootstrap` and `cit-chroot`, which communicate through
`<target>/etc/citstrap/install.toml`. No `cit` subcommand can erase a disk.

`cit-bootstrap` resolves and downloads every package before touching storage,
then either partitions/formats/mounts a disk (`--disk`) or installs into an
already-mounted target (`--target PATH`, pacstrap style). It extracts the
packages, writes `/etc/fstab`, and records the install state for the second
stage.

`cit-chroot` reads that state and finishes the system: configuration, users,
initramfs, bootloader, Secure Boot, and systemd services. GRUB needs a target
disk (from the state or `--disk`); systemd-boot and rEFInd work from the mounted
ESP.

```sh
# Guided full-screen wizard (no storage arguments, terminal required)
sudo cit-bootstrap

# Minimal encrypted UEFI system with LVM and Btrfs subvolumes
sudo cit-bootstrap --disk /dev/nvme0n1 --uefi --encrypt --lvm \
    --fs btrfs --btrfs-subvolumes --swap file:4096 \
    --profile minimal --username citadel --unmount
sudo cit-chroot --target /mnt --mount

# Pacstrap-style install into an already-mounted target
sudo cit-bootstrap --target /mnt --profile minimal
sudo cit-chroot --target /mnt --bootloader systemd-boot

# Inspect the exact plan without touching a disk
cit-bootstrap --print-plan --spec cit-mk/examples/rootfs.toml \
    --disk /dev/sda --bios
```

Both stages are organized around one validated install config, so the TUI,
`--print-plan`, `--dry-run` and an unattended install all run the same plan.

| Capability | Flag or spec section |
|------------|----------------------|
| Guided wizard | no arguments, or `--tui` |
| LUKS2 encryption | `--encrypt`, `--luks-key`, `CITSTRAP_LUKS_PASSPHRASE` |
| LVM | `--lvm` |
| Btrfs subvolumes | `--fs btrfs --btrfs-subvolumes` |
| Swap | `--swap none\|file\|partition\|zram[:MIB]` |
| Bootloaders | `--bootloader grub\|systemd-boot\|refind` |
| Secure Boot | `--secure-boot` (uses `sbctl`) |
| Profiles | `--profile minimal\|desktop\|custom` (`desktop` = KDE Plasma) |
| Extra packages/services | `--package`, `--service` |
| Resumable downloads | re-run with `--resume`; archives are verified |
| Offline install | `--offline` (repository and package caches) |
| Fast mirrors | `--mirror URL`, `--jobs N` |
| Install journal | `/var/cache/citstrap/install.log`, `chroot.log` |

The defaults target Arch Linux's `core`, `extra` and `multilib` repositories
plus the CachyOS `x86_64` repository, with systemd as the init system and the
CachyOS kernel:

| Flag | Default |
|------|---------|
| `--fs` | `ext4` (`btrfs` and `xfs` are also supported) |
| `--init` | `systemd` |
| `--kernel` | `linux-cachyos` |
| `--repos` | `arch/core,arch/extra,arch/multilib,cachyos/cachyos` |
| `--target` | `/mnt` |
| `--timezone` | `UTC` |
| `--locale` | `en_US.UTF-8` |

`--dry-run` resolves the full package closure and prints the disk commands
without changing anything. A normal run downloads every package *before* the
target disk is touched, so a network failure cannot leave a wiped machine with
no system. If a mirror is unreachable, the last successful repository index is
used instead of treating the repository as empty.

## Host installation

CIT merges packages directly into the live host filesystem (`/`). There are no
isolated tier trees: `usr/bin/foo` becomes `/usr/bin/foo`, configuration lands
in `/etc`, and package metadata is kept under `/citadel`:

```sh
sudo cit install ripgrep
cit list
sudo cit upgrade ripgrep
sudo cit remove ripgrep
```

When a command needs root and you run it as a normal user, CIT asks for `sudo`
automatically instead of aborting.

Every installed package is recorded in the registry, along with every file it
owns. `cit remove` deletes **only the files recorded for that package** and
never removes `/` recursively. Files that existed before the install were
backed up; removing the package puts them back and reports how many were
restored.

Safety rules:

- every destination is checked before anything is written;
- a file owned by another package aborts the install;
- an existing file is backed up first and restored if the merge fails; backups
  are kept until the package is removed, so the original file can come back;
- hooks and dependency metadata are stored under `/citadel/alt/<pkg>`, not
  inside the live tree;
- `cit upgrade` updates host-merged packages in place and rolls back if the
  merge fails;
- dependencies already present on the host are detected through the registry
  and host package databases; legacy `/citadel/tN` entries remain readable and
  removable but are never created by new installs.

Backups live under `/citadel/backups/alt/<pkg>/` and are removed once the
package is removed and its original files restored.

Legacy `-t`/`--tier` and `--alt` flags are still accepted so old scripts keep
working, but installs always use the host-merge mode.

## Source builds (`cit sinstall`)

`cit sinstall` builds a package from a recipe or a source tree and then installs
the result through the same host-merge, hook and registry machinery as a
binary package. It can also resolve a package *by name* from a configured
source repository, build its dependencies recursively, and cache the resulting
`.citpkg` artifacts. It is experimental, so pass `-x` (the `sinstal` spelling
is accepted as an alias):

```sh
cit -x sinstall ./app-misc/hello/hello-1.0.ebuild   # Gentoo ebuild
cit -x sinstall ./PKGBUILD                          # Arch PKGBUILD
cit -x sinstall ./hello-1.0                         # source directory
cit -x sinstall hello                               # AUR (default source order)
cit -x sinstall app-misc/hello --repo gentoo        # Gentoo ebuild tree
cit -x sinstall ./PKGBUILD -y                       # build and install on the host
```

Named installs use the `[source/…]` sections of `~/.cit.conf`. When more than
one source repository can provide the name, `sinstall` shows a numbered
selection just like a binary install:

```text
:: hello is available in 2 source repositories:

   1) aur         hello-2.12.3-1         Prints Hello World and more
   2) gentoo      app-misc/hello-2.12.3

Enter a number (default=1):
```

`--repo NAME` selects one source directly and is authoritative, while `-y`
picks the first configured source without prompting. Installed dependencies are
skipped; name-only dependencies may be installed from the configured binary
repositories, while `category/package` atoms from Gentoo recipes are
source-built so a same-named binary from another distribution is never
substituted. Built artifacts are cached under `/citadel/cache/source/`
(falling back to `~/.cache/cit/source/` when that is not writable). Run
`cit clean --all` to remove cached source artifacts.

The build runs in an isolated work directory, stages into a `D`-style image
directory, writes a `CITPKG` manifest, packs a `.citpkg`, and then calls the
normal local installer. The target is not installed until its build has
succeeded.

| Flag | Meaning |
|------|---------|
| `-t/--tier N`, `--alt` | accepted for compatibility and ignored |
| `-y/--noconfirm` | never prompt |
| `--build-dir DIR` | where build trees are created (default `/tmp/cit-build`) |
| `--keep-build` | keep the build tree for inspection |
| `-j/--jobs N` | parallel build jobs (default 2) |
| `--use flag1,flag2` | enabled USE flags for ebuilds |
| `--eclass-dir DIR` | use an external Gentoo eclass directory |
| `--no-deps` | do not build or install dependencies |
| `--prefer-source` | build dependencies from source even when binaries exist |
| `--rebuild` | ignore cached `.citpkg` artifacts |
| `--cache-dir DIR` | override the source artifact cache |
| `--test` | run test phases when the recipe defines them |
| `--manifest FILE` | explicit Manifest for ebuild source verification |

### Ebuilds

Ebuilds are bash recipes written against the Portage API. CIT ships a
Portage-shaped environment (`ebuild_env.sh`) plus a small bundled eclass set
(`toolchain-funcs`, `flag-o-matic`, `multilib`, `autotools`, `cmake`, `meson`,
`ninja-utils`, `multiprocessing`, `desktop`, `xdg`, `bash-completion-r1`,
`wrapper`, `systemd`, `tmpfiles`, `user`, `readme.gentoo-r1`). `inherit` falls
back to `--eclass-dir` when an eclass is not bundled. Named installs from a
remote Gentoo tree fetch any other inherited eclasses automatically, along with
the ebuild's `Manifest` and `files/` payloads; distfiles are verified against
the Manifest's SHA512 sums.

Supported pieces:

- variables: `P`, `PF`, `PV`, `PR`, `PVR`, `PN`, `CATEGORY`, `S`, `WORKDIR`,
  `D`, `ED`, `ROOT`, `EPREFIX`, `DISTDIR`, `FILESDIR`, `CHOST`, `CBUILD`,
  `CFLAGS`, `CXXFLAGS`, `LDFLAGS`, `USE`, `IUSE`, `MAKEOPTS`;
- helpers: `die`, `use`, `usex`, `use_enable`, `use_with`, `dobin`, `dosbin`,
  `doins`, `doexe`, `dolib*`, `dodoc`, `doman`, `dosym`, `dodir`, `fperms`,
  `econf`, `emake`, `einstall`, `unpack`, `eapply`, `get_libdir`, `tc-get*`;
- default phases: `src_unpack`, `src_prepare`, `src_configure`, `src_compile`,
  `src_install` (autotools, CMake, Meson and plain Makefile projects);
- `pkg_preinst`, `pkg_postinst`, `pkg_prerm`, `pkg_postrm` become CIT
  `pre-install`, `post-install`, `pre-remove` and `post-remove` hooks;
- `RDEPEND` is evaluated with the active USE flags and stored as runtime
  dependencies.

Not supported: `emerge`, slots, profiles, `--sync`, use-flag masking and the
full Portage dependency solver. Unsupported constructs fail loudly instead of
silently producing a broken package.

### PKGBUILDs and plain source trees

`PKGBUILD` recipes run with a makepkg-shaped environment (`$srcdir`,
`$pkgdir`, `$startdir`, `prepare`/`build`/`package`, and the `pre_*`/`post_*`
scriptlet functions). Source archives are verified against `md5sums`,
`sha1sums`, `sha256sums`, `sha512sums` or `b2sums` before extraction. A plain
source directory is detected automatically: `configure` (autotools),
`CMakeLists.txt`, `meson.build`, `Cargo.toml`, `go.mod`, or a
`Makefile`/`GNUmakefile`.

Split PKGBUILDs (`pkgname=(…)` with `package_*` functions) are not supported
yet; `sinstall` fails with an explicit error instead of producing a partial
package. VCS (`pkgver()`) recipes build from the current checkout.

## Building `.citpkg` packages

A `.citpkg` is a zstd-compressed tar archive with a `CITPKG` manifest, a
`data/` payload, and optional `hooks/`, `services/` and `mtree/` directories.

```sh
cit build-init mypkg          # create a template
cd mypkg
# edit CITPKG and put files under data/
cit build                     # -> mypkg-1.0.0.citpkg
cit install ./mypkg-1.0.0.citpkg
```

`cit build --dir DIR --output FILE` builds another tree, and
`--manifest FILE` uses an external manifest. The generated template documents
the hook phases and the environment passed to them.

Repository maintenance and image composition are handled by the separate
`cit-mk` tool. See [`cit-mk/README.md`](cit-mk/README.md) for manifest rebuilds,
`index.toml` generation, integrity verification, repository linting and
declarative rootfs/ISO builds.

```sh
cit-mk lint --repo ~/Documents/CitadelOS/citadelrepo/core
cit-mk iso  --spec citadel.toml --check
cit-mk iso  --spec citadel.toml --lock citadel.lock
# Build the canonical CitadelOS 0.1 live ISO (Arch + systemd + CachyOS):
cit-mk iso  --spec cit-mk/examples/citadelos.toml -j8 --force
```

`cit-mk/examples/citadelos.toml` is the one canonical CitadelOS 0.1 live ISO
spec, and `cit-mk/examples/rootfs.toml` describes the installed target root.
Users can copy either spec and edit it to build custom images with `cit-mk`.
`cit-mk iso` accepts both local `.citpkg` repositories and native Arch/CachyOS
repositories (`type = "arch"`), so an image can be built without the private
Citadel repository. Native packages are cached under
`/citadel/cache/cit-mk-packages`. The canonical ISO output is
`out/CitadelOS-0.1-x86_64.iso`; the live root is SquashFS, mounted through a
small initramfs, so it boots in a 1 GiB guest.

## Configuration

Configuration file: `~/.cit.conf`


Supported repository types:
- `arch` - Arch Linux and CachyOS
- `deb` - Debian/Ubuntu/Devuan
- `rpm` - Fedora/RHEL/RPM Fusion
- `xbps` - Void Linux
- `apk` - Alpine Linux

A fresh configuration enables Arch (`core`, `extra`, `multilib`), CachyOS
(`cachyos`), Fedora 43, RPM Fusion (`free`, `nonfree`) and the AUR and Gentoo
source repositories. It never points at a private Citadel repository by
default. The live and installed images ship the same repository set in
`/etc/cit.conf` (and per-user `.cit.conf`).

Source repositories are declared separately and are only used by `sinstall`:

```ini
[source/aur]
type = aur
url = https://aur.archlinux.org
enabled = 1

[source/gentoo]
type = gentoo
url = https://gitweb.gentoo.org/repo/gentoo.git
# Optional: use an existing local Portage tree instead of network fetches.
# path = /var/db/repos/gentoo
enabled = 1
```

`cit generate-conf` writes both sections. When several source repositories can
provide a name, `--repo NAME` selects one; otherwise the configured order is
used (a `category/package` atom tries Gentoo first).

## Package hooks

Every package format ships its own lifecycle scripts, and CIT runs them all.
Six phases are supported:

| Phase         | When it runs                                   |
|---------------|------------------------------------------------|
| pre-install   | before a package's files are unpacked          |
| post-install  | after a package is fully installed             |
| pre-upgrade   | before an installed version is replaced        |
| post-upgrade  | after the replacement is complete              |
| pre-remove    | before a package's files are deleted           |
| post-remove   | after the package directory is gone            |

Hooks are read from the format's native metadata:

| Format        | Hook source                                                        |
|---------------|--------------------------------------------------------------------|
| `.citpkg`     | `hooks/<phase>.sh` inside the archive                              |
| Arch          | `.INSTALL` (`pre_install`, `post_install`, `pre_upgrade`, …) and declarative `usr/share/libalpm/hooks/*.hook` |
| Debian        | `preinst`, `postinst`, `prerm`, `postrm`, plus `config` (debconf)  |
| Alpine        | `.pre-install`, `.post-install`, `.pre-deinstall`, `.post-deinstall`, `.trigger` |
| Void / XBPS   | `INSTALL` / `REMOVE` (called with `pre` / `post`)                  |
| RPM           | `%pre`, `%post`, `%preun`, `%postun` scriptlets                    |

RPM scriptlets that use an embedded interpreter (such as `%pre -p <lua>`)
cannot be executed without linking that interpreter and are skipped with a
warning. Alpine `.trigger` scripts are commands that must act on a live root
and run normally on the host.

Current Arch packages mostly use declarative libalpm hooks instead of
`.INSTALL`. CIT parses `usr/share/libalpm/hooks/*.hook`, matches their
`Package`/`Path` triggers against the transaction, and runs actions whose
`When` is `PostTransaction`. Hooks contributed by packages already on the host are
included, so installing `ca-certificates-mozilla` also evaluates the
certificate hook that belongs to `ca-certificates-utils`. Actions run against
the live host through the compatibility shims. Pre-transaction and removal
hooks are not evaluated yet.

Hook output is streamed to the terminal, so you always see what a package is
doing:

```
:: Running post-install hooks for firefox (1)...
   ┌─ post-install · arch .INSTALL
   │ updating desktop database...
   └─ ok
```

A failing `pre-*` hook aborts the transaction. A failing `post-*` hook is
reported and journalled, but does not throw away an otherwise good install -
the same contract pacman and dpkg use.

Hooks receive a stable environment:

- `CIT_PKG_NAME`, `CIT_PKG_VERSION`, `CIT_PKG_REPO` (and legacy `CIT_PKG_TIER`)
- `CIT_INSTALL_DIR`, `CIT_ROOT`, `CIT_USER`, `CIT_HOOK_PHASE`
- `CIT_OLD_VERSION` during upgrades
- `PKGNAME`, `VERSION`, `UPDATE` (XBPS-compatible aliases)

Hooks are saved to `/citadel/alt/<pkg>/hooks.toml` at install time, so remove
and upgrade can run them later even after the original archive is gone.
Legacy user-scoped entries used `~/.local/share/cit/alt/<pkg>/` and remain
removable.

## Built-in package-manager compatibility

Maintainer scripts are written for a system that has its package manager
installed. CIT installs native packages on systems that have **no** `dpkg`,
`pacman`, `apk`, `xbps` or `rpm` at all, so it brings its own compatibility
layer instead of relying on the host.

For the duration of one hook, CIT creates a private directory with small POSIX
`sh` shims and puts it first in `PATH`. A shim re-enters the running `cit`
binary through the hidden `cit __compat <tool>` entry point, and the shims are
deleted as soon as the hook exits. Nothing is installed into `/usr/bin`, and the
host package manager is never called.

```
hook process
  PATH=/citadel/cache/compat/run-…/bin:/package/usr/bin:…
  dpkg -s foo
    └─ exec cit __compat dpkg -s foo
         └─ answers from the CIT registry
```

Emulated Debian tools:

- `dpkg` (`--compare-versions`, `-s`, `-L`, `-S`, `-l`, `--print-architecture`,
  selections, and the option flags scripts pass around)
- `dpkg-query` (including `-f` / `--showformat` with `${…}` fields and globs)
- `dpkg-divert`, `dpkg-statoverride`, `dpkg-trigger`,
  `dpkg-maintscript-helper`
- `update-alternatives` (install/remove/set/auto/display/query, slaves, and
  scoped symlink creation)
- `debconf` with a real `/usr/share/debconf/confmodule` replacement, template
  `Default`/`Choices` parsing and persisted answers
- `ucf`, `ucfq`, `ucfr`

Generic helpers:

- `systemctl`, `service`, `invoke-rc.d`, `update-rc.d`,
  `deb-systemd-helper`, `deb-systemd-invoke`, `start-stop-daemon`
- `ldconfig`, `update-ca-certificates`, `update-desktop-database`,
  `update-mime-database`, `gtk-update-icon-cache`, `glib-compile-schemas`,
  `fc-cache`, `mandb`, `install-info`, `depmod`, `update-initramfs`,
  `update-grub`, `mkinitcpio`, `systemd-sysusers`, `systemd-tmpfiles`,
  `sysctl`, `pam-auth-update`, `restorecon`, `ischroot`
- `useradd`/`usermod`/`userdel`, `groupadd`/`groupmod`/`groupdel`, `getent`,
  `perl`
- Arch: `pacman` (`-Q`, `-Qq`, `-Qi`, `-Ql`, `-Qo`, `-Qe`, `-Qd`, `-Qt`,
  `-Qm`, `-Qn`, `-Qs`, `-T` and combined flags such as `-Qdtq`),
  `vercmp` (full libalpm ordering), `pacman-key` (maintenance operations such
  as `--populate` succeed without gpg) and `pacman-conf` (`RootDir`, `DBPath`,
  `CacheDir`, `HookDir`, `GPGDir`, `LogFile`, `Architecture`, `--repo-list`)
- read-only queries for `apk`, `xbps-query`, `rpm` and `dnf`/`yum`/`zypper`:
  - `apk` (`info`, `list`, `search`, `version -t`, `who-owns`, `provides`,
    `policy`; global options such as `--root`/`--repository` are parsed and
    applet flags such as `info -e`/`-R`/`-L` are preserved; `apk add`/`del`
    are refused instead of touching the host)
  - `xbps-query` (`-s`, `-S`, `-x`, `-X`, `-o`, `-p`, `-m`, `-H`, `-l`, `-f`),
    `xbps-uhelper` (`getpkgversion`, `getpkgrevision`, `pkgmatch`, `cmpver`),
    `xbps-pkgdb`, `xbps-reconfigure`, `xbps-alternatives`
  - `rpm` combined query flags, `-qi`, `-ql`, `-qf`, `-qc`, `-qd`, `-qR`,
    `--whatprovides`, `--whatrequires`, `--scripts`, `-qp`, `--qf`,
    `--querytags`, `--eval`; `dnf`/`yum`/`zypper` answer version/help and
    refuse transactions
  - `pacman-key`, `pacman-conf`, `vercmp`

Installed packages remember their dependency list even when the format does
not keep metadata in the tree (RPM, APK, XBPS), so `apk info -R`, `rpm -qR`
and the other query shims keep working after the archive is gone.

Repository URLs and package filenames follow the host architecture: Debian
(`amd64`/`arm64`/…), Arch (`x86_64`/`aarch64`/…), RPM, XBPS and APK each get
their own spelling, so the same binary works on non-x86_64 systems.

The `pacman` shim answers from the CIT registry and also reads the host's
`/var/lib/pacman/local` database when one exists. That means an Arch maintainer
script can query both host packages and packages CIT merged into the host.
Hooks that name a
package-manager binary by path (`/usr/bin/pacman`, `usr/bin/pacman-key`,
`vercmp`, …) are rewritten to the bare command, so the shim always wins over a
copy unpacked inside the package.

### Maintainer scripts on the live host

Maintainer scripts run against the live root (`/`), just as they would under
dpkg or pacman. CIT does not rewrite absolute paths and leaves `DPKG_ROOT`
unset. Compatibility state (alternatives, diversions, statoverrides, debconf
answers, ucf state, trigger log) is kept under `/citadel/registry/compat/`.

Debian packages that use debconf also ship a `config` script. CIT runs it
noninteractively before `postinst`, so templates have defaults and `postinst`
does not have to guess.

Limitations, all deliberate:

- the host's `/var/lib/dpkg/status` and `/var/lib/pacman/local` are read when
  present so scripts can see host packages, but CIT never writes to the host
  package database;
- RPM scriptlets that use an embedded interpreter (`%pre -p <lua>`) are skipped
  with a warning;
- scripts that parse tool output beyond the emulated fields may still need
  adjustment — the shims answer the common query shapes rather than every
  dpkg/pacman option.

## Download verification

When a repository index publishes a checksum (Arch `%SHA256SUM%`, Debian
`SHA256:`, RPM `<checksum>`), downloads are verified before anything is
unpacked. A mismatch deletes the file and aborts the install. Every installed
file is also hashed into the registry.

## Safety

- Packages are unpacked into a staging directory first and only merged into
  the host when extraction succeeds, so an interrupted install is never
  mistaken for a successful one.
- Upgrades back up the old files and roll back if the new merge fails.
- Overwritten host files are backed up and restored when the package is
  removed.
- Removed packages are tombstoned in the registry, so `list`, `doctor` and
  `autoremove` stop seeing them.
- `cit fix` cleans staging directories, stale hook scripts and partial
  downloads, and repairs a legacy global `LD_LIBRARY_PATH` in
  `~/.citadel_env.sh`.

## Troubleshooting

- `cit doctor --show` prints a detailed integrity report: registry state,
  missing files, launcher targets and orphaned packages.
- `cit fix` cleans interrupted staging directories, stale hook scripts and
  partial downloads.
- `cit registry-rebuild` rescans installed host entries and legacy trees and
  removes stale package and file records.
- `cit clean --all` clears downloaded packages, repository indexes and cached
  source builds.
- A failed source build can be inspected with `--keep-build`; the build tree is
  left under `/tmp/cit-build/` (or the directory given to `--build-dir`).
- Installed files live at their normal system paths; `cit list` and
  `cit doctor --show` show what CIT owns and whether any recorded file is
  missing.

## Directory structure

CIT keeps only metadata under `/citadel`; package files live on the host:

```text
/citadel/
├── registry/           packages.db, files.db, journal.jsonl, essential.toml
├── registry/compat/    alternatives, diversions, debconf, ucf state
├── cache/              downloaded packages, repository indexes, staging
├── alt/<pkg>/          hooks and dependency metadata for host installs
└── backups/alt/<pkg>/  backups of overwritten host files
```

Repository packages are installed at their normal system paths (`/usr/bin`,
`/usr/lib`, `/etc`, …). Legacy `/citadel/tN` trees from older releases are
still detected by `list`, `remove`, `doctor` and `registry-rebuild` so they can
be cleaned up, but new installs never create them.

have fun using it, bye
