use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use colored::*;
use indicatif::{ProgressBar, ProgressStyle};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use walkdir::WalkDir;

const DEFAULT_REPO: &str = "~/Documents/CitadelOS/citadelrepo/core";

mod iso;
mod lint;
mod spec;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Citpkg {
    pub package: PackageSection,
    #[serde(default)]
    pub tiers: TiersSection,
    #[serde(default)]
    pub dependencies: DepsSection,
    #[serde(default)]
    pub namespaces: NamespacesSection,
    #[serde(default)]
    pub cgroups: Option<CgroupsSection>,
    #[serde(default)]
    pub hooks: Option<HooksSection>,
    #[serde(default)]
    pub services: Option<ServicesSection>,
    #[serde(default)]
    pub files: BTreeMap<String, FileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageSection {
    pub name: String,
    pub version: String,
    #[serde(default = "default_release")]
    pub release: String,
    #[serde(default = "default_arch")]
    pub arch: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub maintainer: String,
    #[serde(default)]
    pub build_date: u64,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub source_sha256: String,
    #[serde(default = "default_suffix")]
    pub suffix: String,
}

fn default_release() -> String {
    "1".to_string()
}
fn default_arch() -> String {
    "x86_64".to_string()
}
fn default_suffix() -> String {
    "cit".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TiersSection {
    #[serde(default = "default_tiers")]
    pub allowed: Vec<u8>,
    #[serde(default = "default_tier")]
    pub default: u8,
}

fn default_tiers() -> Vec<u8> {
    vec![1, 2, 3, 4]
}
fn default_tier() -> u8 {
    1
}

impl Default for TiersSection {
    fn default() -> Self {
        Self {
            allowed: default_tiers(),
            default: default_tier(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DepsSection {
    #[serde(default)]
    pub runtime: Vec<String>,
    #[serde(default)]
    pub optional: Vec<String>,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NamespacesSection {
    #[serde(default)]
    pub mnt: bool,
    #[serde(default)]
    pub pid: bool,
    #[serde(default)]
    pub net: bool,
    #[serde(default)]
    pub uts: bool,
    #[serde(default)]
    pub ipc: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CgroupsSection {
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default)]
    pub cpu: Option<String>,
    #[serde(default)]
    pub io: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HooksSection {
    #[serde(default)]
    pub pre_install: Option<String>,
    #[serde(default)]
    pub post_install: Option<String>,
    #[serde(default)]
    pub pre_remove: Option<String>,
    #[serde(default)]
    pub post_remove: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServicesSection {
    #[serde(default)]
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    #[serde(default)]
    pub hash: String,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub is_symlink: bool,
    #[serde(default)]
    pub symlink_target: Option<String>,
}

fn default_mode() -> String {
    "0644".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    pub repo: RepoMeta,
    #[serde(default)]
    pub packages: BTreeMap<String, IndexPackage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoMeta {
    pub name: String,
    pub arch: String,
    pub updated: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexPackage {
    pub version: String,
    pub release: String,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
    pub tier: u8,
    pub description: String,
    pub homepage: String,
    pub license: String,
    pub depends: Vec<String>,
    pub provides: Vec<String>,
    pub conflicts: Vec<String>,
}

struct PkgMeta {
    description: &'static str,
    license: &'static str,
    homepage: &'static str,
    depends: &'static [&'static str],
    provides: &'static [&'static str],
}

fn pkg_meta(name: &str) -> PkgMeta {
    match name {
        "gmp" => PkgMeta {
            description: "GNU Multiple Precision Arithmetic Library",
            license: "LGPL-3.0-or-later",
            homepage: "https://gmplib.org",
            depends: &[],
            provides: &["libgmp.so.10"],
        },
        "mpfr" => PkgMeta {
            description: "Multiple Precision Floating-Point Reliable Library",
            license: "LGPL-3.0-or-later",
            homepage: "https://www.mpfr.org",
            depends: &["gmp"],
            provides: &["libmpfr.so.6"],
        },
        "mpc" => PkgMeta {
            description: "GNU MPC - complex floating-point arithmetic",
            license: "LGPL-3.0-or-later",
            homepage: "https://www.multiprecision.org/mpc",
            depends: &["gmp", "mpfr"],
            provides: &["libmpc.so.3"],
        },
        "linux-api-headers" => PkgMeta {
            description: "Linux kernel API headers",
            license: "GPL-2.0",
            homepage: "https://www.kernel.org",
            depends: &[],
            provides: &[],
        },
        "glibc" => PkgMeta {
            description: "GNU C Library",
            license: "LGPL-2.1-or-later",
            homepage: "https://www.gnu.org/software/libc",
            depends: &[],
            provides: &[
                "libc.so.6",
                "libm.so.6",
                "libpthread.so.0",
                "libdl.so.2",
                "librt.so.1",
                "libutil.so.1",
                "libanl.so.1",
                "libnsl.so.1",
                "libresolv.so.2",
                "ld-linux-x86-64.so.2",
            ],
        },
        "make" => PkgMeta {
            description: "GNU Make - build automation tool",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/make",
            depends: &["glibc"],
            provides: &["make"],
        },
        "pkgconf" => PkgMeta {
            description: "Package compiler and linker metadata toolkit",
            license: "ISC",
            homepage: "https://pkgconf.org",
            depends: &["glibc"],
            provides: &["pkg-config", "pkgconf"],
        },
        "m4" => PkgMeta {
            description: "GNU M4 macro processor",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/m4",
            depends: &["glibc"],
            provides: &["m4"],
        },
        "autoconf" => PkgMeta {
            description: "GNU Autoconf - configure script generator",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/autoconf",
            depends: &["m4", "perl"],
            provides: &["autoconf"],
        },
        "automake" => PkgMeta {
            description: "GNU Automake - Makefile.in generator",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/automake",
            depends: &["autoconf", "perl"],
            provides: &["automake"],
        },
        "libtool" => PkgMeta {
            description: "GNU Libtool - shared library abstraction",
            license: "GPL-2.0-or-later",
            homepage: "https://www.gnu.org/software/libtool",
            depends: &["glibc"],
            provides: &["libtool"],
        },
        "bison" => PkgMeta {
            description: "GNU Bison - parser generator",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/bison",
            depends: &["m4"],
            provides: &["bison", "yacc"],
        },
        "flex" => PkgMeta {
            description: "Fast Lexical Analyzer Generator",
            license: "BSD-2-Clause",
            homepage: "https://github.com/westes/flex",
            depends: &["glibc"],
            provides: &["flex", "lex"],
        },
        "gettext" => PkgMeta {
            description: "GNU internationalization utilities",
            license: "LGPL-2.1-or-later",
            homepage: "https://www.gnu.org/software/gettext",
            depends: &["glibc"],
            provides: &["gettext", "msgfmt", "xgettext"],
        },
        "texinfo" => PkgMeta {
            description: "GNU documentation system",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/texinfo",
            depends: &["perl"],
            provides: &["makeinfo", "texinfo"],
        },
        "patch" => PkgMeta {
            description: "GNU Patch - apply diffs",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/patch",
            depends: &["glibc"],
            provides: &["patch"],
        },
        "ed" => PkgMeta {
            description: "GNU Ed - line-oriented text editor",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/ed",
            depends: &["glibc"],
            provides: &["ed"],
        },
        "cpio" => PkgMeta {
            description: "GNU Cpio - copy files to/from archives",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/cpio",
            depends: &["glibc"],
            provides: &["cpio"],
        },
        "libcap" => PkgMeta {
            description: "POSIX capabilities library",
            license: "BSD-3-Clause",
            homepage: "https://sites.google.com/site/fullycapable",
            depends: &["glibc"],
            provides: &["libcap.so.2"],
        },
        "libcap-ng" => PkgMeta {
            description: "An alternate POSIX capabilities library",
            license: "LGPL-2.1-or-later",
            homepage: "https://people.redhat.com/sgrubb/libcap-ng",
            depends: &["glibc"],
            provides: &["libcap-ng.so.0"],
        },
        "libseccomp" => PkgMeta {
            description: "Seccomp BPF interface library",
            license: "LGPL-2.1-or-later",
            homepage: "https://github.com/seccomp/libseccomp",
            depends: &["glibc"],
            provides: &["libseccomp.so.2"],
        },
        "libxcrypt" => PkgMeta {
            description: "Extended crypt library",
            license: "LGPL-2.1-or-later",
            homepage: "https://github.com/besser82/libxcrypt",
            depends: &["glibc"],
            provides: &["libcrypt.so.2", "libcrypt.so.1"],
        },
        "attr" => PkgMeta {
            description: "Extended attribute support library",
            license: "GPL-2.0-or-later",
            homepage: "https://savannah.nongnu.org/projects/attr",
            depends: &["glibc"],
            provides: &["libattr.so.1"],
        },
        "acl" => PkgMeta {
            description: "Access Control List library",
            license: "GPL-2.0-or-later",
            homepage: "https://savannah.nongnu.org/projects/acl",
            depends: &["glibc", "attr"],
            provides: &["libacl.so.1"],
        },
        "libarchive" => PkgMeta {
            description: "Multi-format archive and compression library",
            license: "BSD-2-Clause",
            homepage: "https://www.libarchive.org",
            depends: &["glibc", "zlib", "bzip2", "xz", "zstd", "lz4"],
            provides: &["libarchive.so.13"],
        },
        "pcre2" => PkgMeta {
            description: "Perl-compatible regular expression library",
            license: "BSD-3-Clause",
            homepage: "https://www.pcre.org",
            depends: &["glibc"],
            provides: &["libpcre2-8.so.0", "libpcre2-16.so.0", "libpcre2-32.so.0"],
        },
        "expat" => PkgMeta {
            description: "XML parser library",
            license: "MIT",
            homepage: "https://libexpat.github.io",
            depends: &["glibc"],
            provides: &["libexpat.so.1"],
        },
        "libffi" => PkgMeta {
            description: "Portable foreign function interface library",
            license: "MIT",
            homepage: "https://sourceware.org/libffi",
            depends: &["glibc"],
            provides: &["libffi.so.8"],
        },
        "gdbm" => PkgMeta {
            description: "GNU dbm - database library",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/gdbm",
            depends: &["glibc"],
            provides: &["libgdbm.so.6", "libgdbm_compat.so.4"],
        },
        "bzip2" => PkgMeta {
            description: "High-quality block-sorting file compressor",
            license: "BSD-4-Clause",
            homepage: "https://sourceware.org/bzip2",
            depends: &["glibc"],
            provides: &["libbz2.so.1.0", "bzip2", "bunzip2"],
        },
        "lz4" => PkgMeta {
            description: "Extremely fast compression algorithm",
            license: "BSD-2-Clause",
            homepage: "https://github.com/lz4/lz4",
            depends: &["glibc"],
            provides: &["liblz4.so.1", "lz4"],
        },
        "zstd" => PkgMeta {
            description: "Fast real-time compression algorithm",
            license: "BSD-3-Clause",
            homepage: "https://facebook.github.io/zstd",
            depends: &["glibc"],
            provides: &["libzstd.so.1", "zstd"],
        },
        "sqlite" => PkgMeta {
            description: "Embedded SQL database engine",
            license: "Public Domain",
            homepage: "https://sqlite.org",
            depends: &["glibc"],
            provides: &["libsqlite3.so.0", "sqlite3"],
        },
        "libxml2" => PkgMeta {
            description: "XML C parser and toolkit",
            license: "MIT",
            homepage: "https://gitlab.gnome.org/GNOME/libxml2",
            depends: &["glibc", "zlib", "xz"],
            provides: &["libxml2.so.2"],
        },
        "libxslt" => PkgMeta {
            description: "XSLT C library",
            license: "MIT",
            homepage: "https://gitlab.gnome.org/GNOME/libxslt",
            depends: &["glibc", "libxml2"],
            provides: &["libxslt.so.1", "libexslt.so.0"],
        },
        "json-c" => PkgMeta {
            description: "JSON implementation in C",
            license: "MIT",
            homepage: "https://github.com/json-c/json-c",
            depends: &["glibc"],
            provides: &["libjson-c.so.5"],
        },
        "jansson" => PkgMeta {
            description: "C library for encoding, decoding and manipulating JSON",
            license: "MIT",
            homepage: "https://github.com/akheron/jansson",
            depends: &["glibc"],
            provides: &["libjansson.so.4"],
        },
        "libyaml" => PkgMeta {
            description: "YAML 1.1 parser and emitter",
            license: "MIT",
            homepage: "https://pyyaml.org/wiki/LibYAML",
            depends: &["glibc"],
            provides: &["libyaml.so.0", "libyaml-0.so.2"],
        },
        "libevent" => PkgMeta {
            description: "Asynchronous event notification library",
            license: "BSD-3-Clause",
            homepage: "https://libevent.org",
            depends: &["glibc", "openssl"],
            provides: &[
                "libevent.so.2.1",
                "libevent_core.so.2.1",
                "libevent_extra.so.2.1",
            ],
        },
        "libfastjson" => PkgMeta {
            description: "Fast JSON library for C",
            license: "MIT",
            homepage: "https://github.com/rsyslog/libfastjson",
            depends: &["glibc"],
            provides: &["libfastjson.so.4"],
        },
        "libestr" => PkgMeta {
            description: "String handling essentials library",
            license: "LGPL-2.1-or-later",
            homepage: "https://libestr.adiscon.com",
            depends: &["glibc"],
            provides: &["libestr.so.0"],
        },
        "userspace-rcu" => PkgMeta {
            description: "Userspace RCU library",
            license: "LGPL-2.1-or-later",
            homepage: "https://liburcu.org",
            depends: &["glibc"],
            provides: &["liburcu.so.8", "liburcu-common.so.8"],
        },
        "libedit" => PkgMeta {
            description: "BSD line editing library",
            license: "BSD-3-Clause",
            homepage: "https://thrysoee.dk/editline",
            depends: &["glibc", "ncurses"],
            provides: &["libedit.so.0"],
        },
        "procps-ng" => PkgMeta {
            description: "System and process monitoring utilities",
            license: "GPL-2.0-or-later",
            homepage: "https://gitlab.com/procps-ng/procps",
            depends: &["glibc", "ncurses"],
            provides: &["ps", "top", "free", "vmstat"],
        },
        "psmisc" => PkgMeta {
            description: "Utilities for managing processes",
            license: "GPL-2.0-or-later",
            homepage: "https://gitlab.com/psmisc/psmisc",
            depends: &["glibc", "ncurses"],
            provides: &["killall", "pstree", "fuser"],
        },
        "which" => PkgMeta {
            description: "Show the full path of shell commands",
            license: "GPL-3.0-or-later",
            homepage: "https://carlowood.github.io/which",
            depends: &["glibc"],
            provides: &["which"],
        },
        "less" => PkgMeta {
            description: "File pager",
            license: "GPL-3.0-or-later",
            homepage: "https://www.greenwoodsoftware.com/less",
            depends: &["glibc", "ncurses"],
            provides: &["less"],
        },
        "file" => PkgMeta {
            description: "File type identification utility",
            license: "BSD-2-Clause",
            homepage: "https://www.darwinsys.com/file",
            depends: &["glibc", "zlib", "bzip2", "xz"],
            provides: &["file", "libmagic.so.1"],
        },
        "tree" => PkgMeta {
            description: "Recursive directory listing program",
            license: "GPL-2.0-or-later",
            homepage: "http://mama.indstate.edu/users/ice/tree",
            depends: &["glibc"],
            provides: &["tree"],
        },
        "htop" => PkgMeta {
            description: "Interactive process viewer",
            license: "GPL-2.0-or-later",
            homepage: "https://htop.dev",
            depends: &["glibc", "ncurses"],
            provides: &["htop"],
        },
        "tmux" => PkgMeta {
            description: "Terminal multiplexer",
            license: "ISC",
            homepage: "https://github.com/tmux/tmux",
            depends: &["glibc", "ncurses", "libevent"],
            provides: &["tmux"],
        },
        "rsync" => PkgMeta {
            description: "Fast incremental file transfer",
            license: "GPL-3.0-or-later",
            homepage: "https://rsync.samba.org",
            depends: &["glibc", "zlib", "acl", "attr"],
            provides: &["rsync"],
        },
        "vim" => PkgMeta {
            description: "Vi IMproved - text editor",
            license: "Vim",
            homepage: "https://www.vim.org",
            depends: &["glibc", "ncurses"],
            provides: &["vim", "vi"],
        },
        "man-db" => PkgMeta {
            description: "Manual page viewer and indexer",
            license: "GPL-2.0-or-later",
            homepage: "https://man-db.gitlab.io",
            depends: &["glibc", "gdbm", "libpipeline", "zlib"],
            provides: &["man", "mandb"],
        },
        "man-pages" => PkgMeta {
            description: "Linux manual pages",
            license: "Various",
            homepage: "https://www.kernel.org/doc/man-pages",
            depends: &[],
            provides: &[],
        },
        "git" => PkgMeta {
            description: "Distributed version control system",
            license: "GPL-2.0-only",
            homepage: "https://git-scm.com",
            depends: &["glibc", "zlib", "openssl", "curl", "expat", "pcre2"],
            provides: &["git"],
        },
        "iproute2" => PkgMeta {
            description: "Networking and traffic control utilities",
            license: "GPL-2.0-or-later",
            homepage: "https://wiki.linuxfoundation.org/networking/iproute2",
            depends: &["glibc", "libmnl", "libcap"],
            provides: &["ip", "ss", "tc"],
        },
        "iputils" => PkgMeta {
            description: "Network monitoring tools",
            license: "GPL-2.0-or-later",
            homepage: "https://github.com/iputils/iputils",
            depends: &["glibc", "openssl", "libcap"],
            provides: &["ping", "arping", "traceroute"],
        },
        "openssh" => PkgMeta {
            description: "Portable OpenSSH - SSH client and server",
            license: "BSD-2-Clause",
            homepage: "https://www.openssh.com",
            depends: &["glibc", "openssl", "zlib"],
            provides: &["ssh", "sshd", "scp", "sftp"],
        },
        "sudo" => PkgMeta {
            description: "Execute a command as another user",
            license: "ISC",
            homepage: "https://www.sudo.ws",
            depends: &["glibc", "openssl", "pam"],
            provides: &["sudo"],
        },
        "rsyslog" => PkgMeta {
            description: "Enhanced syslog daemon",
            license: "GPL-3.0-or-later",
            homepage: "https://www.rsyslog.com",
            depends: &["glibc", "libestr", "libfastjson", "zlib"],
            provides: &["rsyslogd"],
        },
        "logrotate" => PkgMeta {
            description: "Log rotation utility",
            license: "GPL-2.0-or-later",
            homepage: "https://github.com/logrotate/logrotate",
            depends: &["glibc", "popt"],
            provides: &["logrotate"],
        },
        "cronie" => PkgMeta {
            description: "Cron daemon",
            license: "ISC",
            homepage: "https://github.com/cronie-crond/cronie",
            depends: &["glibc", "pam"],
            provides: &["crond", "crontab"],
        },
        "lvm2" => PkgMeta {
            description: "Logical Volume Manager 2",
            license: "GPL-2.0-or-later",
            homepage: "https://sourceware.org/lvm2",
            depends: &["glibc", "libaio", "udev"],
            provides: &["lvm", "pvcreate", "vgcreate", "lvcreate"],
        },
        "mdadm" => PkgMeta {
            description: "Manage MD RAID arrays",
            license: "GPL-2.0-or-later",
            homepage: "https://git.kernel.org/pub/scm/utils/mdadm/mdadm.git",
            depends: &["glibc"],
            provides: &["mdadm"],
        },
        "cryptsetup" => PkgMeta {
            description: "Disk encryption utility",
            license: "GPL-2.0-or-later",
            homepage: "https://gitlab.com/cryptsetup/cryptsetup",
            depends: &["glibc", "libdevmapper", "popt", "json-c", "openssl"],
            provides: &["cryptsetup"],
        },
        "dosfstools" => PkgMeta {
            description: "DOS filesystem utilities",
            license: "GPL-3.0-or-later",
            homepage: "https://github.com/dosfstools/dosfstools",
            depends: &["glibc"],
            provides: &["mkfs.fat", "fsck.fat"],
        },
        "xfsprogs" => PkgMeta {
            description: "XFS filesystem utilities",
            license: "GPL-2.0-or-later",
            homepage: "https://xfs.org",
            depends: &["glibc", "userspace-rcu", "uuid"],
            provides: &["mkfs.xfs", "xfs_repair"],
        },
        "btrfs-progs" => PkgMeta {
            description: "Btrfs filesystem utilities",
            license: "GPL-2.0-or-later",
            homepage: "https://btrfs.wiki.kernel.org",
            depends: &["glibc", "zstd", "lzo"],
            provides: &["mkfs.btrfs", "btrfs"],
        },
        "squashfs-tools" => PkgMeta {
            description: "SquashFS filesystem tools",
            license: "GPL-2.0-or-later",
            homepage: "https://github.com/plougher/squashfs-tools",
            depends: &["glibc", "zlib", "lz4", "xz", "zstd"],
            provides: &["mksquashfs", "unsquashfs"],
        },
        "nftables" => PkgMeta {
            description: "Netfilter tables userspace tools",
            license: "GPL-2.0-or-later",
            homepage: "https://www.netfilter.org/projects/nftables",
            depends: &["glibc", "libmnl", "libnftnl", "gmp", "readline"],
            provides: &["nft"],
        },
        "iptables" => PkgMeta {
            description: "Netfilter packet filtering tools",
            license: "GPL-2.0-or-later",
            homepage: "https://www.netfilter.org/projects/iptables",
            depends: &["glibc", "libnftnl", "libmnl"],
            provides: &["iptables", "ip6tables", "arptables"],
        },
        "wireguard-tools" => PkgMeta {
            description: "WireGuard VPN tools",
            license: "GPL-2.0-only",
            homepage: "https://www.wireguard.com",
            depends: &["glibc"],
            provides: &["wg", "wg-quick"],
        },
        "wpa_supplicant" => PkgMeta {
            description: "WPA/WPA2/IEEE 802.1X Supplicant",
            license: "BSD-3-Clause",
            homepage: "https://w1.fi/wpa_supplicant",
            depends: &["glibc", "openssl", "dbus", "libnl"],
            provides: &["wpa_supplicant", "wpa_cli"],
        },
        "bash" => PkgMeta {
            description: "GNU Bourne-Again SHell",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/bash",
            depends: &["glibc", "readline", "ncurses"],
            provides: &["sh", "bash"],
        },
        "binutils" => PkgMeta {
            description: "GNU Binutils - linker, assembler, and other tools",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/binutils",
            depends: &["glibc", "zlib"],
            provides: &[
                "ld", "as", "ar", "objcopy", "objdump", "readelf", "strings", "strip",
            ],
        },
        "coreutils" => PkgMeta {
            description: "GNU Core Utilities",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/coreutils",
            depends: &["glibc", "attr", "acl", "gmp", "libcap"],
            provides: &[
                "ls", "cp", "mv", "rm", "cat", "chmod", "chown", "dd", "echo", "head", "tail",
                "wc", "sort", "uniq", "cut", "tr", "tee", "env", "id", "whoami", "uname",
            ],
        },
        "dbus" => PkgMeta {
            description: "D-Bus message bus system",
            license: "GPL-2.0-or-later",
            homepage: "https://www.freedesktop.org/wiki/Software/dbus",
            depends: &["glibc", "expat"],
            provides: &["dbus-daemon", "libdbus-1.so.3"],
        },
        "dhcpcd" => PkgMeta {
            description: "DHCP client daemon",
            license: "BSD-2-Clause",
            homepage: "https://github.com/NetworkConfiguration/dhcpcd",
            depends: &["glibc"],
            provides: &["dhcpcd"],
        },
        "diffutils" => PkgMeta {
            description: "GNU Diffutils - compare files",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/diffutils",
            depends: &["glibc"],
            provides: &["diff", "diff3", "sdiff", "cmp"],
        },
        "e2fsprogs" => PkgMeta {
            description: "Ext2/3/4 filesystem utilities",
            license: "GPL-2.0-or-later",
            homepage: "http://e2fsprogs.sourceforge.net",
            depends: &["glibc", "util-linux"],
            provides: &[
                "mkfs.ext4",
                "fsck.ext4",
                "tune2fs",
                "dumpe2fs",
                "e2fsck",
                "libext2fs.so.2",
                "libcom_err.so.2",
            ],
        },
        "elogind" => PkgMeta {
            description: "Standalone logind implementation",
            license: "LGPL-2.1-or-later",
            homepage: "https://github.com/elogind/elogind",
            depends: &["glibc", "dbus", "libcap", "pam", "acl"],
            provides: &["elogind", "libelogind.so.0", "logind"],
        },
        "findutils" => PkgMeta {
            description: "GNU Find Utilities",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/findutils",
            depends: &["glibc"],
            provides: &["find", "xargs", "locate", "updatedb"],
        },
        "gawk" => PkgMeta {
            description: "GNU awk - pattern scanning and processing",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/gawk",
            depends: &["glibc", "readline", "mpfr"],
            provides: &["awk", "gawk"],
        },
        "grep" => PkgMeta {
            description: "GNU Grep - print lines matching a pattern",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/grep",
            depends: &["glibc", "pcre2"],
            provides: &["grep", "egrep", "fgrep"],
        },
        "gzip" => PkgMeta {
            description: "GNU Gzip - compression utility",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/gzip",
            depends: &["glibc"],
            provides: &["gzip", "gunzip", "zcat"],
        },
        "kmod" => PkgMeta {
            description: "Kernel module tools",
            license: "LGPL-2.1-or-later",
            homepage: "https://github.com/kmod-project/kmod",
            depends: &["glibc", "zlib", "xz", "zstd", "openssl"],
            provides: &[
                "modprobe",
                "insmod",
                "rmmod",
                "lsmod",
                "depmod",
                "libkmod.so.2",
            ],
        },
        "ncurses" => PkgMeta {
            description: "Terminal handling library",
            license: "MIT",
            homepage: "https://invisible-island.net/ncurses",
            depends: &["glibc"],
            provides: &[
                "libncurses.so.6",
                "libncursesw.so.6",
                "libtinfo.so.6",
                "libpanel.so.6",
                "libmenu.so.6",
                "libform.so.6",
            ],
        },
        "openssl" => PkgMeta {
            description: "TLS/SSL and crypto library",
            license: "Apache-2.0",
            homepage: "https://www.openssl.org",
            depends: &["glibc"],
            provides: &["libssl.so.3", "libcrypto.so.3", "openssl"],
        },
        "polkit" => PkgMeta {
            description: "PolicyKit - authorization framework",
            license: "LGPL-2.1-or-later",
            homepage: "https://gitlab.freedesktop.org/polkit/polkit",
            depends: &["glibc", "dbus", "elogind", "expat", "pam"],
            provides: &["polkitd", "pkexec", "libpolkit-gobject-1.so.0"],
        },
        "readline" => PkgMeta {
            description: "GNU Readline library",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/readline",
            depends: &["glibc", "ncurses"],
            provides: &["libreadline.so.8", "libhistory.so.8"],
        },
        "sed" => PkgMeta {
            description: "GNU Sed - stream editor",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/sed",
            depends: &["glibc", "acl"],
            provides: &["sed"],
        },
        "shadow" => PkgMeta {
            description: "Shadow password suite",
            license: "GPL-2.0-or-later",
            homepage: "https://github.com/shadow-maint/shadow",
            depends: &["glibc", "pam", "attr", "acl"],
            provides: &[
                "useradd", "usermod", "userdel", "groupadd", "passwd", "chsh", "login",
            ],
        },
        "tar" => PkgMeta {
            description: "GNU Tar - archiving utility",
            license: "GPL-3.0-or-later",
            homepage: "https://www.gnu.org/software/tar",
            depends: &["glibc", "acl"],
            provides: &["tar"],
        },
        "NetworkManager" => PkgMeta {
            description: "Network management daemon",
            license: "GPL-2.0-or-later",
            homepage: "https://networkmanager.dev",
            depends: &[
                "glibc",
                "dbus",
                "elogind",
                "polkit",
                "libndp",
                "jansson",
                "wpa_supplicant",
                "dhcpcd",
            ],
            provides: &["NetworkManager", "nmcli", "nmtui"],
        },
        "zlib" => PkgMeta {
            description: "zlib compression library",
            license: "Zlib",
            homepage: "https://zlib.net",
            depends: &["glibc"],
            provides: &["libz.so.1"],
        },
        "neofetch" => PkgMeta {
            description: "A command-line system information tool written in bash",
            license: "MIT",
            homepage: "https://github.com/dylanaraps/neofetch",
            depends: &["bash", "glibc"],
            provides: &["neofetch"],
        },
        "util-linux" => PkgMeta {
            description: "Miscellaneous system utilities",
            license: "GPL-2.0-or-later",
            homepage: "https://github.com/util-linux/util-linux",
            depends: &["glibc"],
            provides: &[
                "mount",
                "umount",
                "lsblk",
                "blkid",
                "fdisk",
                "sfdisk",
                "cfdisk",
                "losetup",
                "findmnt",
                "dmesg",
                "su",
                "sulogin",
                "hwclock",
                "agetty",
                "setpriv",
                "prlimit",
                "nsenter",
                "unshare",
                "switch_root",
                "chrt",
                "taskset",
                "ionice",
                "flock",
                "logger",
                "rename",
                "whereis",
                "cal",
                "col",
                "colcrt",
                "colrm",
                "column",
                "hexdump",
                "look",
                "more",
                "rev",
                "script",
                "scriptreplay",
                "ul",
                "wall",
                "write",
                "zramctl",
                "libblkid.so.1",
                "libmount.so.1",
                "libuuid.so.1",
                "libsmartcols.so.1",
                "libfdisk.so.1",
            ],
        },
        "xz" => PkgMeta {
            description: "XZ compression utilities and liblzma",
            license: "0BSD AND LGPL-2.1-or-later AND GPL-2.0-or-later",
            homepage: "https://tukaani.org/xz",
            depends: &["glibc"],
            provides: &[
                "xz",
                "unxz",
                "xzcat",
                "lzma",
                "unlzma",
                "lzcat",
                "liblzma.so.5",
            ],
        },
        _ => PkgMeta {
            description: "",
            license: "",
            homepage: "",
            depends: &[],
            provides: &[],
        },
    }
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("sha256:{}", hex_encode(&hasher.finalize())))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

fn read_citpkg(pkg_path: &Path) -> Result<Citpkg> {
    let file = fs::File::open(pkg_path)?;
    let zstd = zstd::Decoder::new(file)?;
    let mut archive = tar::Archive::new(zstd);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_path_buf();
        if path == Path::new("CITPKG") {
            let mut content = String::new();
            entry.read_to_string(&mut content)?;
            return toml::from_str(&content)
                .with_context(|| format!("parse CITPKG in {}", pkg_path.display()));
        }
    }
    anyhow::bail!("CITPKG not found in {}", pkg_path.display())
}

fn scan_files(data_dir: &Path) -> Result<BTreeMap<String, FileEntry>> {
    use std::os::unix::fs::PermissionsExt;

    let mut result = BTreeMap::new();
    if !data_dir.exists() {
        return Ok(result);
    }

    for entry in WalkDir::new(data_dir).into_iter() {
        let entry = entry?;
        let path = entry.path();
        if path == data_dir {
            continue;
        }
        let rel = path.strip_prefix(data_dir)?;
        let rel_str = rel.to_string_lossy().to_string();

        let meta = fs::symlink_metadata(path)?;
        // Directories are implied by the files they contain and are not
        // recorded, matching `cit build`.
        if meta.is_dir() {
            continue;
        }

        let is_symlink = meta.file_type().is_symlink();
        if !is_symlink && !meta.is_file() {
            // FIFOs, sockets and device nodes are not regular files and are
            // not hashed.
            continue;
        }
        let symlink_target = if is_symlink {
            Some(fs::read_link(path)?.to_string_lossy().to_string())
        } else {
            None
        };

        let hash = if is_symlink {
            String::new()
        } else {
            sha256_file(path)?
        };

        let mode = format!("{:04o}", meta.permissions().mode() & 0o7777);

        result.insert(
            rel_str,
            FileEntry {
                hash,
                mode,
                size: if is_symlink { 0 } else { meta.len() },
                is_symlink,
                symlink_target,
            },
        );
    }
    Ok(result)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary directory that removes itself, even when a command fails.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("cit-mk-{}-{}-{}", std::process::id(), now_ts(), id));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base)
            .with_context(|| format!("create temporary directory {}", base.display()))?;
        Ok(Self(base))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn now_ts() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Every regular `.citpkg` file in a repository, sorted by name.
fn packages_in(repo: &Path) -> Result<Vec<PathBuf>> {
    let mut packages: Vec<PathBuf> = fs::read_dir(repo)
        .with_context(|| format!("read repository {}", repo.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            fs::symlink_metadata(path)
                .map(|meta| meta.file_type().is_file())
                .unwrap_or(false)
                && !path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'))
                && path.extension().is_some_and(|ext| ext == "citpkg")
        })
        .collect();
    packages.sort();
    Ok(packages)
}

fn package_noun(count: usize) -> &'static str {
    if count == 1 {
        "package"
    } else {
        "packages"
    }
}

fn cmd_manifest(repo: &Path) -> Result<()> {
    let pkgs = packages_in(repo)?;
    println!(
        "{} Rebuilding manifests for {} {} in {}",
        "::".bold(),
        pkgs.len(),
        package_noun(pkgs.len()),
        repo.display()
    );
    if pkgs.is_empty() {
        println!("{}", "No .citpkg files found.".yellow());
        return Ok(());
    }

    let pb = ProgressBar::new(pkgs.len() as u64);
    pb.set_style(
        ProgressStyle::with_template("  {msg:40} [{bar:30}] {pos}/{len}")?.progress_chars("=>-"),
    );

    let mut updated = 0;
    let mut failed = 0;

    for pkg_path in &pkgs {
        let filename = pkg_path.file_name().unwrap().to_string_lossy().to_string();
        pb.set_message(filename.clone());

        match process_one(pkg_path, repo) {
            Ok(files) => {
                updated += 1;
                pb.println(format!("  {} {} ({} files)", "✓".green(), filename, files));
            }
            Err(e) => {
                failed += 1;
                pb.suspend(|| {
                    eprintln!("  {} {}: {}", "✗".red(), filename, e);
                });
            }
        }
        pb.inc(1);
    }
    pb.finish_and_clear();

    println!();
    if failed == 0 {
        println!(
            "{} Updated {} {}.",
            "✓".green().bold(),
            updated,
            package_noun(updated)
        );
        println!(
            "{}",
            format!(
                "  Run `cit-mk index --repo {}` to refresh index.toml.",
                repo.display()
            )
            .dimmed()
        );
        Ok(())
    } else {
        println!(
            "{} Updated {}, failed {}.",
            "✗".red().bold(),
            updated,
            failed
        );
        anyhow::bail!("{} package(s) failed", failed)
    }
}

fn repo_name(repo: &Path) -> String {
    let dir = repo
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .or_else(|| {
            repo.canonicalize().ok().and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().to_string())
            })
        })
        .unwrap_or_else(|| "core".to_string());
    format!("citadel/{}", dir)
}

fn archive_path_is_safe(path: &Path) -> bool {
    !path.is_absolute()
        && path.components().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

/// Returns true when `link`, interpreted relative to `base`, cannot escape the
/// archive root.
fn relative_link_is_safe(base: &Path, link: &Path) -> bool {
    if link.is_absolute() {
        return false;
    }
    let mut depth = base
        .components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count() as isize;
    for component in link.components() {
        match component {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn process_one(pkg_path: &Path, repo: &Path) -> Result<usize> {
    let filename = pkg_path.file_name().unwrap().to_string_lossy().to_string();
    let mut manifest = read_citpkg(pkg_path)?;
    let name = manifest.package.name.trim().to_string();
    if name.is_empty() {
        anyhow::bail!("CITPKG has an empty package name");
    }
    if name.contains('/') {
        anyhow::bail!("invalid package name '{}'", name);
    }
    if !filename.starts_with(&format!("{}-", name)) {
        anyhow::bail!(
            "package name '{}' does not match filename '{}'",
            name,
            filename
        );
    }

    let mut files = BTreeMap::new();
    let mut hardlinks: Vec<(String, PathBuf, String)> = Vec::new();

    // First pass: hash files and collect their metadata. Entries are not
    // extracted, so ownership, hard links and unusual entry types survive.
    {
        let file = fs::File::open(pkg_path)?;
        let zstd = zstd::Decoder::new(file)?;
        let mut archive = tar::Archive::new(zstd);

        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_path_buf();
            if !archive_path_is_safe(&path) {
                anyhow::bail!("unsafe path in archive: {}", path.display());
            }
            if path == Path::new("CITPKG") {
                continue;
            }

            let header = entry.header().clone();
            let entry_type = header.entry_type();
            if entry_type.is_dir() {
                continue;
            }

            let rel = match path.strip_prefix("data") {
                Ok(rel) if !rel.as_os_str().is_empty() => rel.to_path_buf(),
                _ => continue,
            };
            let rel_str = rel.to_string_lossy().to_string();
            let mode = format!("{:04o}", header.mode()? & 0o7777);

            if entry_type.is_symlink() {
                let link = entry
                    .link_name()?
                    .ok_or_else(|| anyhow::anyhow!("symlink without target: {}", path.display()))?
                    .to_path_buf();
                if !relative_link_is_safe(rel.parent().unwrap_or(Path::new("")), &link) {
                    anyhow::bail!(
                        "unsafe symlink in archive: {} -> {}",
                        path.display(),
                        link.display()
                    );
                }
                files.insert(
                    rel_str,
                    FileEntry {
                        hash: String::new(),
                        mode,
                        size: 0,
                        is_symlink: true,
                        symlink_target: Some(link.to_string_lossy().to_string()),
                    },
                );
            } else if entry_type.is_hard_link() {
                let link = entry
                    .link_name()?
                    .ok_or_else(|| anyhow::anyhow!("hard link without target: {}", path.display()))?
                    .to_path_buf();
                if !relative_link_is_safe(Path::new(""), &link) {
                    anyhow::bail!(
                        "unsafe hard link in archive: {} -> {}",
                        path.display(),
                        link.display()
                    );
                }
                let target = match link.strip_prefix("data") {
                    Ok(rel) if !rel.as_os_str().is_empty() => rel.to_path_buf(),
                    _ => link,
                };
                hardlinks.push((rel_str, target, mode));
            } else if entry_type.is_file() {
                let mut hasher = Sha256::new();
                let mut buf = [0u8; 65536];
                loop {
                    let read = entry.read(&mut buf)?;
                    if read == 0 {
                        break;
                    }
                    hasher.update(&buf[..read]);
                }
                files.insert(
                    rel_str,
                    FileEntry {
                        hash: format!("sha256:{}", hex_encode(&hasher.finalize())),
                        mode,
                        size: header.size()?,
                        is_symlink: false,
                        symlink_target: None,
                    },
                );
            }
        }
    }

    for (path, target, mode) in hardlinks {
        let target_key = target.to_string_lossy().to_string();
        let source = files
            .get(&target_key)
            .ok_or_else(|| anyhow::anyhow!("hard link target not found: {}", target.display()))?;
        files.insert(
            path,
            FileEntry {
                hash: source.hash.clone(),
                mode,
                size: source.size,
                is_symlink: source.is_symlink,
                symlink_target: source.symlink_target.clone(),
            },
        );
    }

    let files_count = files.len();
    manifest.files = files;

    let meta = pkg_meta(&name);
    // The table is authoritative for known packages. Unknown packages keep
    // whatever metadata their CITPKG already carries.
    if !meta.description.is_empty() {
        manifest.package.description = meta.description.to_string();
        manifest.package.license = meta.license.to_string();
        if !meta.homepage.is_empty() {
            manifest.package.homepage = meta.homepage.to_string();
        }
        manifest.dependencies.runtime = meta.depends.iter().map(|s| s.to_string()).collect();
        manifest.dependencies.provides = meta.provides.iter().map(|s| s.to_string()).collect();
    }
    if manifest.package.maintainer.is_empty() {
        manifest.package.maintainer = "spazmatizm <spazmatizm@citadelos.dev>".to_string();
    }
    if manifest.package.source.is_empty() {
        manifest.package.source = repo_name(repo);
    }

    let manifest_str = toml::to_string_pretty(&manifest)?;
    let new_pkg_path = repo.join(format!(".{}.tmp", filename));

    let result = (|| -> Result<()> {
        let input = fs::File::open(pkg_path)?;
        let zstd = zstd::Decoder::new(input)?;
        let mut archive = tar::Archive::new(zstd);

        let out = fs::File::create(&new_pkg_path)?;
        let zstd_out = zstd::Encoder::new(out, 9)?;
        let mut builder = tar::Builder::new(zstd_out);

        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_str.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(now_ts());
        builder.append_data(&mut header, "CITPKG", manifest_str.as_bytes())?;

        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_path_buf();
            if path == Path::new("CITPKG") {
                continue;
            }
            if !archive_path_is_safe(&path) {
                anyhow::bail!("unsafe path in archive: {}", path.display());
            }
            let mut header = entry.header().clone();
            if let Some(link) = entry.link_name()? {
                header.set_link_name(&link)?;
            }
            builder.append_data(&mut header, &path, &mut entry)?;
        }

        builder.finish()?;
        let zstd_out = builder.into_inner()?;
        zstd_out.finish()?;
        Ok(())
    })();

    if let Err(e) = result {
        let _ = fs::remove_file(&new_pkg_path);
        return Err(e);
    }

    fs::rename(&new_pkg_path, pkg_path)
        .with_context(|| format!("replace {}", pkg_path.display()))?;
    Ok(files_count)
}

fn cmd_index(repo: &Path, output: &Path, name: Option<&str>, arch: &str) -> Result<()> {
    let pkgs = packages_in(repo)?;
    println!(
        "{} Generating index for {} {}",
        "::".bold(),
        pkgs.len(),
        package_noun(pkgs.len())
    );
    if pkgs.is_empty() {
        println!("{}", "No .citpkg files found.".yellow());
        return Ok(());
    }

    let mut index = Index {
        repo: RepoMeta {
            name: name
                .map(|s| s.to_string())
                .unwrap_or_else(|| repo_name(repo)),
            arch: arch.to_string(),
            updated: now_ts(),
        },
        packages: BTreeMap::new(),
    };

    let pb = ProgressBar::new(pkgs.len() as u64);
    pb.set_style(
        ProgressStyle::with_template("  {msg:40} [{bar:30}] {pos}/{len}")?.progress_chars("=>-"),
    );

    let mut failed = 0;

    for pkg_path in &pkgs {
        let filename = pkg_path.file_name().unwrap().to_string_lossy().to_string();
        pb.set_message(filename.clone());

        let manifest = match read_citpkg(pkg_path) {
            Ok(m) => m,
            Err(e) => {
                failed += 1;
                pb.suspend(|| {
                    eprintln!("  {} {}: {}", "✗".red(), filename, e);
                });
                pb.inc(1);
                continue;
            }
        };

        let name = manifest.package.name.trim().to_string();
        if name.is_empty() {
            failed += 1;
            pb.suspend(|| {
                eprintln!("  {} {}: empty package name", "✗".red(), filename);
            });
            pb.inc(1);
            continue;
        }
        if index.packages.contains_key(&name) {
            failed += 1;
            pb.suspend(|| {
                eprintln!(
                    "  {} {}: duplicate package name '{}'",
                    "✗".red(),
                    filename,
                    name
                );
            });
            pb.inc(1);
            continue;
        }

        let meta = fs::metadata(pkg_path)?;
        let sha256 = sha256_file(pkg_path)?;

        index.packages.insert(
            name,
            IndexPackage {
                version: manifest.package.version.clone(),
                release: manifest.package.release.clone(),
                filename: filename.clone(),
                sha256,
                size: meta.len(),
                tier: 0,
                description: manifest.package.description.clone(),
                homepage: manifest.package.homepage.clone(),
                license: manifest.package.license.clone(),
                depends: manifest.dependencies.runtime.clone(),
                provides: manifest.dependencies.provides.clone(),
                conflicts: manifest.dependencies.conflicts.clone(),
            },
        );

        pb.inc(1);
    }
    pb.finish_and_clear();

    if failed > 0 {
        anyhow::bail!(
            "{} package(s) could not be indexed; index.toml was not written",
            failed
        );
    }

    let content = toml::to_string_pretty(&index)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let tmp = output.with_extension("toml.tmp");
    fs::write(&tmp, content).with_context(|| format!("write {}", tmp.display()))?;
    if let Err(error) = fs::rename(&tmp, output) {
        let _ = fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("replace {}", output.display()));
    }

    println!();
    println!(
        "{} {} ({} {})",
        "✓".green().bold(),
        output.display(),
        index.packages.len(),
        package_noun(index.packages.len())
    );
    Ok(())
}

fn cmd_verify(repo: &Path) -> Result<()> {
    let pkgs = packages_in(repo)?;
    println!(
        "{} Verifying {} {} in {}",
        "::".bold(),
        pkgs.len(),
        package_noun(pkgs.len()),
        repo.display()
    );
    if pkgs.is_empty() {
        println!("{}", "No .citpkg files found.".yellow());
        return Ok(());
    }

    let index_path = repo.join("index.toml");
    let index = if index_path.is_file() {
        let text = fs::read_to_string(&index_path)
            .with_context(|| format!("read {}", index_path.display()))?;
        Some(
            toml::from_str::<Index>(&text)
                .with_context(|| format!("parse {}", index_path.display()))?,
        )
    } else {
        None
    };
    if index.is_none() {
        println!("{}", "No index.toml; skipping index checks.".dimmed());
    }

    let pb = ProgressBar::new(pkgs.len() as u64);
    pb.set_style(
        ProgressStyle::with_template("  {msg:40} [{bar:30}] {pos}/{len}")?.progress_chars("=>-"),
    );

    let mut ok = 0;
    let mut bad = 0;

    for pkg_path in &pkgs {
        let filename = pkg_path.file_name().unwrap().to_string_lossy().to_string();
        pb.set_message(filename.clone());
        let mut problems: Vec<String> = Vec::new();

        let index_entry = index.as_ref().and_then(|index| {
            index
                .packages
                .iter()
                .find(|(_, entry)| entry.filename == filename)
        });

        if let Some((_, entry)) = index_entry {
            let meta = fs::metadata(pkg_path)?;
            if meta.len() != entry.size {
                problems.push(format!(
                    "size mismatch with index.toml ({} != {})",
                    entry.size,
                    meta.len()
                ));
            }
            let sha256 = sha256_file(pkg_path)?;
            if sha256 != entry.sha256 {
                problems.push("sha256 mismatch with index.toml".to_string());
            }
        } else if index.is_some() {
            problems.push("not listed in index.toml".to_string());
        }

        let manifest = match read_citpkg(pkg_path) {
            Ok(m) => Some(m),
            Err(e) => {
                problems.push(format!("manifest: {}", e));
                None
            }
        };

        if let Some(manifest) = &manifest {
            if !filename.starts_with(&format!("{}-", manifest.package.name)) {
                problems.push(format!(
                    "filename does not match package name '{}'",
                    manifest.package.name
                ));
            }
        }

        if let (Some((index_name, entry)), Some(manifest)) = (index_entry, &manifest) {
            if index_name != &manifest.package.name {
                problems.push(format!(
                    "index name '{}' does not match manifest name '{}'",
                    index_name, manifest.package.name
                ));
            }
            if entry.version != manifest.package.version {
                problems.push(format!(
                    "index version '{}' does not match manifest version '{}'",
                    entry.version, manifest.package.version
                ));
            }
            if entry.release != manifest.package.release {
                problems.push(format!(
                    "index release '{}' does not match manifest release '{}'",
                    entry.release, manifest.package.release
                ));
            }
        }

        if let Some(manifest) = &manifest {
            let tmp = TempDir::new()?;
            let unpack = (|| -> Result<()> {
                let file = fs::File::open(pkg_path)?;
                let zstd = zstd::Decoder::new(file)?;
                let mut archive = tar::Archive::new(zstd);
                archive.unpack(tmp.path())?;
                Ok(())
            })();

            match unpack {
                Err(e) => problems.push(format!("unpack: {}", e)),
                Ok(()) => {
                    let actual = scan_files(&tmp.path().join("data"))?;
                    for (path, expected) in &manifest.files {
                        match actual.get(path) {
                            Some(actual) => {
                                if actual.is_symlink != expected.is_symlink {
                                    problems.push(format!("type mismatch: {}", path));
                                } else if expected.is_symlink {
                                    if actual.symlink_target != expected.symlink_target {
                                        problems.push(format!("symlink target mismatch: {}", path));
                                    }
                                } else if actual.hash != expected.hash {
                                    problems.push(format!("hash mismatch: {}", path));
                                }
                                // Symlink modes are not portable across tar
                                // implementations, so only compare real files
                                // and directories.
                                if !expected.is_symlink && actual.mode != expected.mode {
                                    problems.push(format!(
                                        "mode mismatch: {} ({} != {})",
                                        path, actual.mode, expected.mode
                                    ));
                                }
                            }
                            None => {
                                // Older manifests recorded directories. An
                                // entry with no hash and no symlink metadata is
                                // a directory that may legitimately be absent.
                                let looks_like_directory = expected.hash.is_empty()
                                    && !expected.is_symlink
                                    && expected.symlink_target.is_none();
                                if !looks_like_directory {
                                    problems.push(format!("missing: {}", path));
                                }
                            }
                        }
                    }
                    for path in actual.keys() {
                        if !manifest.files.contains_key(path) {
                            problems.push(format!("unexpected file: {}", path));
                        }
                    }
                }
            }
        }

        if problems.is_empty() {
            ok += 1;
            pb.println(format!("  {} {}", "✓".green(), filename));
        } else {
            bad += 1;
            pb.suspend(|| {
                for problem in &problems {
                    eprintln!("  {} {}: {}", "✗".red(), filename, problem);
                }
            });
        }
        pb.inc(1);
    }
    pb.finish_and_clear();

    let mut stale = 0;
    if let Some(index) = &index {
        let present: std::collections::HashSet<String> = pkgs
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        for (name, entry) in &index.packages {
            if !present.contains(&entry.filename) {
                println!(
                    "  {} index entry '{}' points to missing {}",
                    "✗".red(),
                    name,
                    entry.filename
                );
                stale += 1;
            }
        }
    }

    println!();
    if bad == 0 && stale == 0 {
        println!(
            "{} {} {} verified.",
            "✓".green().bold(),
            ok,
            package_noun(ok)
        );
        Ok(())
    } else {
        println!(
            "{} {} verified, {} failed, {} stale index entr{}.",
            "✗".red().bold(),
            ok,
            bad,
            stale,
            if stale == 1 { "y" } else { "ies" }
        );
        anyhow::bail!("{} verification problem(s)", bad + stale)
    }
}

#[derive(Parser)]
#[command(name = "cit-mk", version)]
#[command(about = "CitadelOS package and image tooling")]
#[command(after_help = "Examples:
  cit-mk manifest --repo ~/Documents/CitadelOS/citadelrepo/core
  cit-mk index --repo ~/Documents/CitadelOS/citadelrepo/core
  cit-mk verify --repo ~/Documents/CitadelOS/citadelrepo/core
  cit-mk lint --repo ~/Documents/CitadelOS/citadelrepo/core
  cit-mk iso --spec citadel.toml --check
  cit-mk iso --spec citadel.toml --lock citadel.lock")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Rebuild CITPKG manifests (files, hashes, metadata)
    Manifest {
        /// Repository directory containing .citpkg files
        #[arg(long, value_name = "DIR", default_value = DEFAULT_REPO)]
        repo: String,
    },
    /// Generate index.toml from the packages in a repository
    Index {
        /// Repository directory containing .citpkg files
        #[arg(long, value_name = "DIR", default_value = DEFAULT_REPO)]
        repo: String,
        /// Output path (default: <repo>/index.toml)
        #[arg(long, value_name = "FILE")]
        output: Option<String>,
        /// Repository name written to index.toml (default: citadel/<dir>)
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Architecture written to index.toml
        #[arg(long, value_name = "ARCH", default_value = "x86_64")]
        arch: String,
    },
    /// Verify package integrity and index consistency
    Verify {
        /// Repository directory containing .citpkg files
        #[arg(long, value_name = "DIR", default_value = DEFAULT_REPO)]
        repo: String,
    },
    /// Check repository policy: dependencies, conflicts, files and metadata
    Lint {
        /// Repository directory containing .citpkg files
        #[arg(long, value_name = "DIR", default_value = DEFAULT_REPO)]
        repo: String,
        /// Treat warnings as failures
        #[arg(long)]
        strict: bool,
    },
    /// Build a rootfs or bootable ISO from a declarative image spec
    Iso {
        /// Image specification (TOML)
        #[arg(long, value_name = "FILE")]
        spec: String,
        /// Resolve and validate only; do not write anything
        #[arg(long)]
        check: bool,
        /// Write a lockfile with exact package versions and hashes
        #[arg(long, value_name = "FILE")]
        lock: Option<String>,
        /// Verify the resolution against the lockfile instead of writing it
        #[arg(long)]
        locked: bool,
        /// Replace an existing output path
        #[arg(long)]
        force: bool,
        /// Override the output path from the spec
        #[arg(long, value_name = "PATH")]
        output: Option<String>,
        /// Number of parallel download jobs (default: available cores)
        #[arg(short = 'j', long, value_name = "N")]
        jobs: Option<usize>,
    },
}

fn expand_path(s: &str) -> PathBuf {
    let home = || std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    if s == "~" {
        return PathBuf::from(home());
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return PathBuf::from(home()).join(rest);
    }
    PathBuf::from(s)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Manifest { repo } => cmd_manifest(&expand_path(&repo))?,
        Commands::Index {
            repo,
            output,
            name,
            arch,
        } => {
            let repo_path = expand_path(&repo);
            let out = output
                .map(|s| expand_path(&s))
                .unwrap_or_else(|| repo_path.join("index.toml"));
            cmd_index(&repo_path, &out, name.as_deref(), &arch)?;
        }
        Commands::Verify { repo } => cmd_verify(&expand_path(&repo))?,
        Commands::Lint { repo, strict } => lint::cmd_lint(&expand_path(&repo), strict)?,
        Commands::Iso {
            spec,
            check,
            lock,
            locked,
            force,
            output,
            jobs,
        } => {
            iso::cmd_iso(iso::IsoOptions {
                spec: expand_path(&spec),
                check,
                lock: lock.map(|path| expand_path(&path)),
                locked,
                force,
                output: output.map(|path| expand_path(&path)),
                jobs,
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_manifest(name: &str) -> Citpkg {
        Citpkg {
            package: PackageSection {
                name: name.to_string(),
                version: "1.0".to_string(),
                release: "1".to_string(),
                arch: "x86_64".to_string(),
                license: "MIT".to_string(),
                description: "old description".to_string(),
                homepage: String::new(),
                maintainer: String::new(),
                build_date: 0,
                source: String::new(),
                source_url: String::new(),
                source_sha256: String::new(),
                suffix: "cit".to_string(),
            },
            tiers: TiersSection::default(),
            dependencies: DepsSection::default(),
            namespaces: NamespacesSection::default(),
            cgroups: None,
            hooks: None,
            services: None,
            files: BTreeMap::new(),
        }
    }

    fn write_package(path: &Path, manifest: &Citpkg, files: &[(&str, &[u8])]) -> Result<()> {
        let out = fs::File::create(path)?;
        let zstd = zstd::Encoder::new(out, 3)?;
        let mut tar = tar::Builder::new(zstd);

        let manifest_str = toml::to_string_pretty(manifest)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_str.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "CITPKG", manifest_str.as_bytes())?;

        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, format!("data/{}", name), *content)?;
        }

        tar.finish()?;
        let zstd = tar.into_inner()?;
        zstd.finish()?;
        Ok(())
    }

    #[test]
    fn hex_encoding_is_lowercase() {
        assert_eq!(hex_encode(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn sha256_matches_the_known_digest() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("abc");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn scan_files_records_symlinks() {
        let dir = TempDir::new().unwrap();
        let data = dir.path().join("data");
        fs::create_dir_all(data.join("usr/bin")).unwrap();
        fs::write(data.join("usr/bin/tool"), b"x").unwrap();
        std::os::unix::fs::symlink("tool", data.join("usr/bin/link")).unwrap();

        let files = scan_files(&data).unwrap();
        let link = files.get("usr/bin/link").unwrap();
        assert!(link.is_symlink);
        assert_eq!(link.symlink_target.as_deref(), Some("tool"));
        assert!(files.contains_key("usr/bin/tool"));
    }

    #[test]
    fn manifest_refreshes_known_metadata_and_files() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("bash-1.0-1-x86_64.citpkg");
        write_package(&pkg, &test_manifest("bash"), &[("usr/bin/bash", b"hello")]).unwrap();

        let files = process_one(&pkg, dir.path()).unwrap();
        assert_eq!(files, 1);

        let manifest = read_citpkg(&pkg).unwrap();
        assert_eq!(manifest.package.description, "GNU Bourne-Again SHell");
        assert_eq!(manifest.package.license, "GPL-3.0-or-later");
        assert!(manifest.dependencies.runtime.contains(&"glibc".to_string()));
        assert!(manifest.files.contains_key("usr/bin/bash"));
    }

    #[test]
    fn manifest_rejects_a_filename_mismatch() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("other-1.0-1-x86_64.citpkg");
        write_package(&pkg, &test_manifest("bash"), &[("usr/bin/bash", b"hi")]).unwrap();

        assert!(process_one(&pkg, dir.path()).is_err());
    }

    #[test]
    fn manifest_preserves_unknown_metadata() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("custom-1.0-1-x86_64.citpkg");
        let mut manifest = test_manifest("custom");
        manifest.package.description = "custom description".to_string();
        manifest.dependencies.runtime = vec!["foo".to_string()];
        manifest.dependencies.provides = vec!["bar".to_string()];
        write_package(&pkg, &manifest, &[("usr/bin/custom", b"x")]).unwrap();

        process_one(&pkg, dir.path()).unwrap();

        let manifest = read_citpkg(&pkg).unwrap();
        assert_eq!(manifest.package.license, "MIT");
        assert_eq!(manifest.package.description, "custom description");
        assert_eq!(manifest.dependencies.runtime, vec!["foo"]);
        assert_eq!(manifest.dependencies.provides, vec!["bar"]);
    }

    fn write_package_with_hardlink(
        path: &Path,
        manifest: &Citpkg,
        target: &str,
        link: &str,
        content: &[u8],
    ) -> Result<()> {
        let out = fs::File::create(path)?;
        let zstd = zstd::Encoder::new(out, 3)?;
        let mut tar = tar::Builder::new(zstd);

        let manifest_str = toml::to_string_pretty(manifest)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_str.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "CITPKG", manifest_str.as_bytes())?;

        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, target, content)?;

        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Link);
        header.set_size(0);
        header.set_mode(0o644);
        header.set_link_name(target)?;
        header.set_cksum();
        tar.append_data(&mut header, link, std::io::empty())?;

        tar.finish()?;
        let zstd = tar.into_inner()?;
        zstd.finish()?;
        Ok(())
    }

    fn write_package_with_symlink(
        path: &Path,
        manifest: &Citpkg,
        target: &str,
        link_path: &str,
        link_target: &str,
        content: &[u8],
    ) -> Result<()> {
        let out = fs::File::create(path)?;
        let zstd = zstd::Encoder::new(out, 3)?;
        let mut tar = tar::Builder::new(zstd);

        let manifest_str = toml::to_string_pretty(manifest)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_str.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "CITPKG", manifest_str.as_bytes())?;

        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, target, content)?;

        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name(link_target)?;
        header.set_cksum();
        tar.append_data(&mut header, link_path, std::io::empty())?;

        tar.finish()?;
        let zstd = tar.into_inner()?;
        zstd.finish()?;
        Ok(())
    }

    #[test]
    fn manifest_records_symlinks() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("links-1.0-1-x86_64.citpkg");
        write_package_with_symlink(
            &pkg,
            &test_manifest("links"),
            "data/usr/bin/tool",
            "data/usr/bin/link",
            "tool",
            b"hello",
        )
        .unwrap();

        let files = process_one(&pkg, dir.path()).unwrap();
        assert_eq!(files, 2);

        let manifest = read_citpkg(&pkg).unwrap();
        let link = manifest.files.get("usr/bin/link").unwrap();
        assert!(link.is_symlink);
        assert_eq!(link.symlink_target.as_deref(), Some("tool"));
        assert!(link.hash.is_empty());

        cmd_index(
            dir.path(),
            &dir.path().join("index.toml"),
            Some("citadel/test"),
            "x86_64",
        )
        .unwrap();
        cmd_verify(dir.path()).unwrap();
    }

    #[test]
    fn manifest_preserves_hooks_and_services() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("custom-1.0-1-x86_64.citpkg");
        let mut manifest = test_manifest("custom");
        manifest.hooks = Some(HooksSection {
            pre_install: Some("hooks/pre-install.sh".to_string()),
            post_install: None,
            pre_remove: None,
            post_remove: Some("hooks/post-remove.sh".to_string()),
        });
        manifest.services = Some(ServicesSection {
            files: vec!["services/custom.service".to_string()],
        });
        write_package(&pkg, &manifest, &[("usr/bin/custom", b"x")]).unwrap();

        process_one(&pkg, dir.path()).unwrap();

        let manifest = read_citpkg(&pkg).unwrap();
        assert_eq!(
            manifest.hooks.unwrap().pre_install.as_deref(),
            Some("hooks/pre-install.sh")
        );
        assert_eq!(
            manifest.services.unwrap().files,
            vec!["services/custom.service"]
        );
    }

    #[test]
    fn manifest_preserves_top_level_entries() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("custom-1.0-1-x86_64.citpkg");
        let out = fs::File::create(&pkg).unwrap();
        let zstd = zstd::Encoder::new(out, 3).unwrap();
        let mut tar = tar::Builder::new(zstd);

        let manifest_str = toml::to_string_pretty(&test_manifest("custom")).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(manifest_str.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "CITPKG", manifest_str.as_bytes())
            .unwrap();

        for (path, content) in [
            ("data/usr/bin/custom", b"x".as_slice()),
            ("hooks/pre-install.sh", b"#!/bin/sh\n".as_slice()),
            ("services/custom.service", b"[Unit]\n".as_slice()),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, path, content).unwrap();
        }

        tar.finish().unwrap();
        let zstd = tar.into_inner().unwrap();
        zstd.finish().unwrap();

        process_one(&pkg, dir.path()).unwrap();

        let file = fs::File::open(&pkg).unwrap();
        let zstd = zstd::Decoder::new(file).unwrap();
        let mut archive = tar::Archive::new(zstd);
        let paths: Vec<String> = archive
            .entries()
            .unwrap()
            .map(|entry| entry.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(paths.contains(&"hooks/pre-install.sh".to_string()));
        assert!(paths.contains(&"services/custom.service".to_string()));
        assert!(paths.contains(&"data/usr/bin/custom".to_string()));
    }

    #[test]
    fn manifest_records_hardlinks_as_regular_files() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("hard-1.0-1-x86_64.citpkg");
        write_package_with_hardlink(
            &pkg,
            &test_manifest("hard"),
            "data/usr/bin/tool",
            "data/usr/bin/tool-link",
            b"hello",
        )
        .unwrap();

        process_one(&pkg, dir.path()).unwrap();

        let manifest = read_citpkg(&pkg).unwrap();
        let link = manifest.files.get("usr/bin/tool-link").unwrap();
        assert!(!link.is_symlink);
        assert_eq!(link.hash, manifest.files.get("usr/bin/tool").unwrap().hash);
        assert_eq!(link.size, 5);
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        assert!(!archive_path_is_safe(Path::new("../evil")));
        assert!(!archive_path_is_safe(Path::new("/etc/passwd")));
        assert!(archive_path_is_safe(Path::new("data/usr/bin/tool")));
        assert!(relative_link_is_safe(
            Path::new("usr/bin"),
            Path::new("../lib/tool")
        ));
        assert!(!relative_link_is_safe(
            Path::new("usr/bin"),
            Path::new("../../../evil")
        ));
    }

    #[test]
    fn index_contains_packages() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("bash-1.0-1-x86_64.citpkg");
        write_package(&pkg, &test_manifest("bash"), &[("usr/bin/bash", b"hi")]).unwrap();

        let output = dir.path().join("index.toml");
        cmd_index(dir.path(), &output, Some("citadel/test"), "x86_64").unwrap();

        let index: Index = toml::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
        let entry = index.packages.get("bash").unwrap();
        assert_eq!(entry.filename, "bash-1.0-1-x86_64.citpkg");
        assert!(entry.sha256.starts_with("sha256:"));
    }

    #[test]
    fn verify_rejects_a_stale_index() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("bash-1.0-1-x86_64.citpkg");
        write_package(&pkg, &test_manifest("bash"), &[("usr/bin/bash", b"hi")]).unwrap();

        process_one(&pkg, dir.path()).unwrap();
        let index_path = dir.path().join("index.toml");
        cmd_index(dir.path(), &index_path, Some("citadel/test"), "x86_64").unwrap();

        let text = fs::read_to_string(&index_path).unwrap();
        fs::write(&index_path, text.replace("sha256:", "sha256:00")).unwrap();

        assert!(cmd_verify(dir.path()).is_err());
    }

    #[test]
    fn index_rejects_duplicate_package_names() {
        let dir = TempDir::new().unwrap();
        for filename in ["bash-1.0-1-x86_64.citpkg", "bash-2.0-1-x86_64.citpkg"] {
            write_package(
                &dir.path().join(filename),
                &test_manifest("bash"),
                &[("usr/bin/bash", b"hi")],
            )
            .unwrap();
        }

        let output = dir.path().join("index.toml");
        assert!(cmd_index(dir.path(), &output, Some("citadel/test"), "x86_64").is_err());
        assert!(!output.exists());
    }

    #[test]
    fn verify_accepts_a_consistent_repository() {
        let dir = TempDir::new().unwrap();
        let pkg = dir.path().join("bash-1.0-1-x86_64.citpkg");
        write_package(&pkg, &test_manifest("bash"), &[("usr/bin/bash", b"hi")]).unwrap();

        process_one(&pkg, dir.path()).unwrap();
        cmd_index(
            dir.path(),
            &dir.path().join("index.toml"),
            Some("citadel/test"),
            "x86_64",
        )
        .unwrap();
        cmd_verify(dir.path()).unwrap();
    }
}
