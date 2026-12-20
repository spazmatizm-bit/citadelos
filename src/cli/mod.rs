use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "cit",
    about = "Citadel Package Manager — universal Linux package manager",
    long_about = "CIT installs packages from Arch, Debian, RPM, XBPS and APK repositories \
                  with one command. Packages are merged directly into the live host \
                  filesystem, with metadata and backups kept under /citadel. CIT runs \
                  native lifecycle hooks and can build packages from source.",
    version,
    after_help = "Configuration: ~/.cit.conf\n\
                  Experimental commands: cit -x --help\n\n\
                  Examples:\n  \
                  cit search firefox\n  \
                  cit install firefox\n  \
                  cit count\n  \
                  cit install ripgrep\n  \
                  cit install ripgrep\n  \
                  cit -x sinstall hello\n  \
                  cit doctor"
)]
pub struct Args {
    /// Enable experimental commands (sinstall)
    #[arg(short = 'x', long = "experimental", global = true)]
    pub experimental: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Search packages across all configured repositories
    #[command(alias = "find")]
    Search {
        /// Package name or substring to search for
        pattern: String,
    },

    /// Install one or more binary packages or package groups
    #[command(alias = "add")]
    Install {
        /// Package name(s) or group(s)
        #[arg(required = true, num_args = 1..)]
        packages: Vec<String>,

        /// Force a specific repository (e.g. arch/core)
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Deprecated: accepted for compatibility; packages are always installed on the host
        #[arg(short = 't', long = "tier", hide = true)]
        tier: Option<u8>,

        /// Dependency mode: none, shallow, or full
        #[arg(
            long = "deps",
            default_value = "shallow",
            value_parser = ["none", "shallow", "full"]
        )]
        deps: String,

        /// Do not ask for confirmation
        #[arg(short = 'y', long = "noconfirm")]
        noconfirm: bool,

        /// Show what would be installed without changing anything
        #[arg(long = "dry-run")]
        dry_run: bool,

        /// Deprecated: accepted for compatibility; packages always install on the host
        #[arg(long = "alt", hide = true)]
        alt: bool,
    },

    /// Build and install a package from source
    #[command(hide = true, alias = "sinstal", alias = "source-install")]
    Sinstall {
        /// Package name or path to an ebuild, PKGBUILD, or source directory
        package: String,

        /// Source repository to use (e.g. aur, gentoo)
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Deprecated: accepted for compatibility; packages always install on the host
        #[arg(short = 't', long = "tier", hide = true)]
        tier: Option<u8>,

        /// Deprecated: accepted for compatibility; packages always install on the host
        #[arg(long = "alt", hide = true)]
        alt: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long = "noconfirm")]
        noconfirm: bool,

        /// Directory for build trees (default: /tmp/cit-build)
        #[arg(long = "build-dir")]
        build_dir: Option<String>,

        /// Keep the build tree after a successful install
        #[arg(long = "keep-build")]
        keep_build: bool,

        /// Parallel build jobs
        #[arg(short = 'j', long = "jobs", default_value = "2")]
        jobs: usize,

        /// Directory containing Gentoo eclasses (default: bundled set)
        #[arg(long = "eclass-dir")]
        eclass_dir: Option<String>,

        /// Enabled USE flags (comma separated)
        #[arg(long = "use", value_delimiter = ',')]
        use_flags: Vec<String>,

        /// Do not build or install dependencies
        #[arg(long = "no-deps")]
        no_deps: bool,

        /// Build dependencies from source even when a binary package exists
        #[arg(long = "prefer-source")]
        prefer_source: bool,

        /// Ignore cached source-build artifacts
        #[arg(long = "rebuild")]
        rebuild: bool,

        /// Directory for cached source-build .citpkg artifacts
        #[arg(long = "cache-dir")]
        cache_dir: Option<String>,

        /// Run test phases when the recipe defines them
        #[arg(long = "test")]
        test: bool,

        /// Explicit Manifest file for ebuild source verification
        #[arg(long = "manifest")]
        manifest: Option<String>,
    },

    /// Remove an installed package
    #[command(alias = "rm", alias = "uninstall")]
    Remove {
        /// Package name
        package: String,

        /// Remove even when dependency checks fail
        #[arg(long)]
        force: bool,

        /// Do not ask for confirmation
        #[arg(short = 'y', long = "noconfirm")]
        noconfirm: bool,

        /// Do not remove orphaned dependencies
        #[arg(long = "no-deps")]
        no_deps: bool,
    },

    /// Upgrade a single package
    #[command(alias = "up")]
    Upgrade {
        /// Package name
        package: String,

        /// Do not ask for confirmation
        #[arg(short = 'y', long = "noconfirm")]
        noconfirm: bool,
    },

    /// Upgrade all installed packages
    Update {
        /// Do not ask for confirmation
        #[arg(short = 'y', long = "noconfirm")]
        noconfirm: bool,
    },

    /// List installed packages
    #[command(alias = "ls")]
    List,

    /// Print only the number of packages installed through cit
    #[command(alias = "installed-count")]
    Count,

    /// Refresh repository metadata caches
    RefreshRepos {
        /// Refresh only this repository
        #[arg(short, long)]
        repo: Option<String>,

        /// Ignore cache freshness checks
        #[arg(short, long)]
        force: bool,
    },

    /// Rebuild the package registry from installed trees
    RegistryRebuild,

    /// Check system integrity and report problems
    Doctor {
        /// Show detailed diagnostic information
        #[arg(long)]
        show: bool,
    },

    /// Show recent package activity
    News {
        /// Limit to one package
        package: Option<String>,

        /// Deprecated: accepted for compatibility and ignored
        #[arg(short = 't', long = "tier", hide = true)]
        tier: Option<u8>,

        /// Number of entries to show
        #[arg(short = 'n', long = "limit", default_value = "20")]
        limit: usize,
    },

    /// Manage essential packages
    Essential {
        #[command(subcommand)]
        action: EssentialAction,
    },

    /// Build a .citpkg from a directory
    Build {
        /// Source directory (default: current directory)
        #[arg(long)]
        dir: Option<String>,

        /// Use this CITPKG manifest instead of <dir>/CITPKG
        #[arg(long)]
        manifest: Option<String>,

        /// Output .citpkg path (default: <name>-<version>.citpkg)
        #[arg(short, long)]
        output: Option<String>,
    },

    /// Create a new .citpkg template
    BuildInit {
        /// Package name
        name: String,
    },

    /// Remove orphaned auto-installed dependencies
    Autoremove {
        /// Do not ask for confirmation
        #[arg(short = 'y', long = "noconfirm")]
        noconfirm: bool,
    },

    /// Clean package and repository caches
    Clean {
        /// Remove repository and source-build caches as well as downloads
        #[arg(long)]
        all: bool,
    },

    /// Repair interrupted transactions and stale state
    Fix,

    /// Generate a default ~/.cit.conf
    GenerateConf,
}

#[derive(Subcommand, Debug)]
pub enum EssentialAction {
    /// List essential packages
    List,

    /// Mark a package as essential
    Add {
        /// Package name
        package: String,

        /// Deprecated: accepted for compatibility and ignored
        #[arg(short = 't', long = "tier", default_value = "0", hide = true)]
        tier: u8,
    },

    /// Remove a package from the essential set
    Remove {
        /// Package name
        package: String,
    },
}
