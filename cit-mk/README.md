# cit-mk

Repository and image tooling for CitadelOS `.citpkg` packages.

`cit-mk` is the build-time companion to `cit`: `cit` installs packages on a
running system, while `cit-mk` curates repositories and composes bootable
images.

## Commands

| Command | Purpose |
|---|---|
| `manifest` | Rebuild `CITPKG` manifests inside packages |
| `index` | Generate `index.toml` from a repository |
| `verify` | Check packages against manifests and the index |
| `lint` | Check repository policy as a whole |
| `iso` | Compose a rootfs or bootable ISO from a spec |

### `manifest`

Rebuilds the `CITPKG` manifest inside every `.citpkg` in a repository:

- rescans `data/` and records files, modes, sizes, hashes and symlink targets;
- fills metadata from the built-in package table (known packages only);
- preserves hooks, services, mtree data and any other top-level archive
  entries;
- rewrites packages without extracting them, so ownership, timestamps, hard
  links and unusual entry types are retained;
- updates each package atomically and rejects unsafe archive paths or links.

Directories are not recorded in `files`; they are implied by the files they
contain, matching `cit build`.

```sh
cit-mk manifest --repo ~/Documents/CitadelOS/citadelrepo/core
```

### `index`

Generates `index.toml` from the packages in a repository. The index is keyed by
package name and includes version, filename, SHA-256, size, metadata and
dependency/provides/conflicts data.

```sh
cit-mk index --repo ~/Documents/CitadelOS/citadelrepo/core
cit-mk index --repo ~/Documents/CitadelOS/citadelrepo/core --output /tmp/index.toml
cit-mk index --repo ~/Documents/CitadelOS/citadelrepo/extra --name citadel/extra
```

The repository name defaults to `citadel/<directory-name>`; `--name` overrides
it. `--arch` defaults to `x86_64`.

### `verify`

Checks each package against its manifest and, when present, against
`index.toml`:

- manifest parsing;
- file hashes, modes and symlink targets;
- missing and unexpected files;
- package size and SHA-256 against the index;
- index name, version and release consistency with the manifest;
- stale index entries.

If a repository has no `index.toml`, only per-package checks run.

```sh
cit-mk verify --repo ~/Documents/CitadelOS/citadelrepo/core
```

### `lint`

Reasons about the repository as a whole instead of one package at a time:

- unsatisfied `depends` entries (warnings: the package may live in another
  repository);
- declared `conflicts` between packages in the repository;
- the same file shipped by multiple packages, including conflicting content;
- dangling or escaping symlinks;
- empty descriptions, licenses, homepages and versions;
- duplicate package names and filename/name mismatches.

```sh
cit-mk lint --repo ~/Documents/CitadelOS/citadelrepo/core
cit-mk lint --repo ~/Documents/CitadelOS/citadelrepo/core --strict
```

Warnings are reported but only fail the command with `--strict`. Errors such as
file conflicts always fail.

### `iso`

Composes an image from a declarative TOML spec. The spec describes the image,
not how packages are built: package recipes stay in `cit build`, `sinstal` and
`cit-mk manifest`.

```sh
cit-mk iso --spec citadel.toml --check
cit-mk iso --spec citadel.toml -j8
cit-mk iso --spec citadel.toml --lock citadel.lock
cit-mk iso --spec citadel.toml --locked --lock citadel.lock
```

- `--check` resolves and validates the closure without writing anything.
- `-j/--jobs N` sets parallel native-package downloads (default: all cores).
- `--lock FILE` writes the exact package versions and SHA-256 values.
- `--locked` verifies the resolution against an existing lockfile.
- `--force` replaces an existing output path.
- `--output PATH` overrides `[image] output`.

#### Canonical CitadelOS 0.1 live ISO

`examples/citadelos.toml` is the one canonical spec for the CitadelOS 0.1 live
ISO. It builds from public Arch Linux (`core`/`extra`/`multilib`) and CachyOS
(`cachyos`) repositories with systemd and the `linux-cachyos` kernel, without
using the private Citadel repository. Branding files are copied from
`examples/branding/` through `[files]`, and `/etc/cit.conf` configures the full
in-image repository set (Arch, CachyOS, Fedora 43, RPM Fusion, AUR, Gentoo).
`examples/rootfs.toml` is the matching installed-target spec.

```sh
cit-mk iso --spec examples/citadelos.toml --check
cit-mk iso --spec examples/citadelos.toml -j8 --force
```

The canonical output is `out/CitadelOS-0.1-x86_64.iso`. The relevant parts:

```toml
[image]
id = "citadelos"
pretty_name = "CitadelOS"
version = "0.1"
format = "iso"
output = "out/CitadelOS-0.1-x86_64.iso"
logo = "citadelos-logo"      # LOGO= in os-release (KDE About this System)

[base]
libc = "glibc"
init = "systemd"
shell = "/bin/bash"

[kernel]
package = "linux-cachyos"   # kernel comes from the package
cmdline = "loglevel=4 quiet console=tty0 console=ttyS0"

[repos]
"cachyos/cachyos" = { url = "https://mirror.cachyos.org/repo/x86_64/cachyos", type = "arch", priority = 30, distro = "cachyos" }
"arch/core"       = { url = "https://geo.mirror.pkgbuild.com/core/os/x86_64", type = "arch", priority = 20, distro = "arch" }
"arch/extra"      = { url = "https://geo.mirror.pkgbuild.com/extra/os/x86_64", type = "arch", priority = 15, distro = "arch" }
"arch/multilib"   = { url = "https://geo.mirror.pkgbuild.com/multilib/os/x86_64", type = "arch", priority = 15, distro = "arch" }

[packages]
base = ["base", "systemd", "systemd-sysvcompat", "dbus", "networkmanager",
        "iwd", "openssh", "sudo", "linux-cachyos", "linux-firmware",
        "grub", "efibootmgr", "os-prober", "mkinitcpio", "mkinitcpio-busybox",
        "squashfs-tools", "fastfetch", "nano", "vim", "iproute2"]

[services]
enable = ["NetworkManager", "sshd", "getty@tty1", "serial-getty@ttyS0"]

[files]
"/usr/share/citadel/logo.txt" = "branding/logo.txt"
"/usr/share/icons/hicolor/512x512/apps/citadelos-logo.png" = "branding/citadelos-logo.png"
"/usr/share/icons/hicolor/64x64/apps/citadelos-logo.png" = "branding/citadelos-logo-64.png"
"/etc/fastfetch/config.jsonc" = "branding/fastfetch.jsonc"
"/etc/systemd/system/getty@tty1.service.d/autologin.conf" = "branding/getty-autologin.conf"
"/etc/cit.conf" = "cit.conf"
"/usr/bin/cit-installer" = "../../scripts/cit-installer"
"/usr/bin/setup-desktop" = "../../scripts/setup-desktop"
```

To build a custom image, copy `examples/citadelos.toml` (or
`examples/rootfs.toml`) and edit its package list, services or files.
`[image] logo` names the icon written to `LOGO=` in `/etc/os-release` and
`/usr/lib/os-release`; install matching PNGs under
`/usr/share/icons/hicolor/<size>/apps/` and `/usr/share/pixmaps/` so desktop
environments such as KDE can display it in "About this System".

#### Local `.citpkg` image

A spec can also resolve a local repository:

```toml
schema = 1

[image]
id = "citadel"
pretty_name = "CitadelOS"
version = "0.2.0"
arch = "x86_64"
format = "iso"              # rootfs | iso
output = "out/citadel.iso"
hostname = "citadel"
include_repo = true         # copy the selected packages to /citadel/core

[base]
libc = "glibc"
init = "systemd"
shell = "/bin/sh"

[kernel]
path = "/boot/vmlinuz-linux"
cmdline = "quiet loglevel=4 console=tty0"

[repos]
core = { url = "/srv/citadelrepo/core", priority = 10 }
# extra = { url = "/srv/citadelrepo/extra", priority = 20 }
# vendor = { url = "/srv/citadelrepo/vendor", priority = 5, only = ["linux-*"] }

[packages]
base = ["bash", "coreutils", "util-linux", "systemd", "cit"]
extra = ["fastfetch"]
exclude = ["gcc", "make"]

[users]
default = "citadel"
groups = ["wheel", "audio", "video", "network"]
uid = 1000

[locale]
timezone = "UTC"
keymap = "us"
language = "C.UTF-8"

[network]
manager = "NetworkManager"

[services]
enable = ["NetworkManager"]

[verify]
required = ["/usr/bin", "/etc/os-release", "/etc/passwd"]
```

#### Resolution rules

- Repositories use either `.citpkg` + `index.toml` (`type = "citpkg"`) or a
  native Arch/CachyOS repository (`type = "arch"`). Other native formats are
  validated but not yet extractable.
- `priority` decides between repositories that provide the same package; the
  highest priority wins. Version is used to break ties.
- Explicitly requested roots are resolved before dependency walking, so a
  package named directly wins over a higher-priority package that only provides
  the same virtual name.
- `repo/package` pins a package to one repository.
- `provides` satisfies dependencies, so `libfoo` can be provided by any package
  that declares it.
- `ignore = ["systemd*"]` blocks names from a repository; `only = ["linux-*"]`
  restricts a repository to matching names.
- `exclude` in `[packages]` fails the build if an excluded package is required
  by something else.
- File conflicts are errors, except for regenerated caches such as
  `/usr/share/info/dir`, `gconv-modules.cache` and `gschemas.compiled`.

#### What the builder generates

- `/etc/os-release`, `hostname`, `hosts`, `fstab`, `machine-id`;
- `/etc/passwd`, `group`, `shadow` and the default user's home;
- `/etc/locale.conf`, `vconsole.conf`, `/etc/localtime`, `/etc/timezone`;
- `/etc/cit.conf` (and per-user `.cit.conf`) for the image's repositories;
- files declared under `[files]`, copied relative to the spec file;
- systemd unit links in `/etc/systemd/system/multi-user.target.wants`
  (template units such as `getty@tty1` are instantiated from their template),
  with legacy runit links only for non-systemd specs;
- `/usr/bin/init` pointed at the image's real init when available;
- a CA bundle when the image ships `ca-certificates` symlinks;
- `/init` and a GRUB menu for ISO output.

For `format = "rootfs"`, the output is a directory. For `format = "iso"`, the
root is packed into `boot/rootfs.squashfs`, a small initramfs carries busybox,
kmod, util-linux and the storage modules, mounts the SquashFS through an
overlay, and `grub-mkrescue` produces a hybrid BIOS/EFI image.

#### ISO host tools

`iso` uses system tools for the boot artifacts:

- `cpio` and `gzip` for the initramfs;
- `mksquashfs` for the live root;
- `grub-mkrescue`, `xorriso`, `mtools` (`mformat`, `mcopy`) for the ISO.

`--check` reports missing tools before doing any work.

The live root is a SquashFS image mounted through a small initramfs, so the
CitadelOS ISO boots comfortably in a 1 GiB guest and does not unpack the whole
root into RAM.

## Default repository

`manifest`, `index`, `verify` and `lint` default to
`~/Documents/CitadelOS/citadelrepo/core`.

## Notes

- `manifest` rewrites packages in place. The built-in table is authoritative for
  known packages; unknown packages keep their existing metadata.
- `manifest` changes package bytes, so always regenerate the index afterwards.
- Typical release flow: `manifest` → `index` → `verify` → `lint` → `iso`.
- `verify` exits non-zero when a package or index entry fails.
- `lint` exits non-zero on errors, or on warnings with `--strict`.
- Native packages are cached in `/citadel/cache/cit-mk-packages`; remove that
  directory to force a fresh download.
- Dangling symlinks that point into `/run`, `/proc`, `/sys` or `/dev` are
  expected in a staged root and are not verification errors.
- Unknown packages keep their existing description, license, dependency and
  provides fields. Add them to the built-in table in `src/main.rs` to manage
  metadata centrally.
