use cit::{citadel, citpkg, cli, compat, install, repo};
use clap::Parser;
use colored::Colorize;

fn print_experimental_help() {
    println!(
        "Citadel Package Manager — Experimental (v{})",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("Experimental commands (require -x):");
    println!("  sinstall       Build and install a package from source");
    println!();
    println!("Stable commands:");
    println!("  search            Search for packages");
    println!("  install           Install a binary package");
    println!("  remove            Remove a package");
    println!("  upgrade           Upgrade a single package");
    println!("  update            Update all packages");
    println!("  list              List installed packages");
    println!("  count             Print the number of installed packages");
    println!("  refresh-repos     Refresh repository caches");
    println!("  registry-rebuild  Rebuild the registry from disk");
    println!("  doctor            Check system integrity");
    println!("  news              Show recent CIT activity");
    println!("  essential         Manage essential packages");
    println!("  build             Build a .citpkg from a directory");
    println!("  build-init        Create a new .citpkg template");
    println!("  autoremove        Remove orphaned dependencies");
    println!("  clean             Clean caches");
    println!("  fix               Fix interrupted transactions");
    println!("  generate-conf     Generate a default configuration file");
    println!();
    println!("Options:");
    println!("  -x, --experimental  Enable experimental commands");
    println!("  -h, --help          Print help");
    println!("  -V, --version       Print version");
}

fn main() {
    // Behave like a normal Unix CLI when the output is piped into `head`, etc.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let raw_args: Vec<String> = std::env::args().collect();
    let has_x = raw_args.iter().any(|a| a == "-x" || a == "--experimental");
    let has_help = raw_args.iter().any(|a| a == "--help" || a == "-h");

    // Internal entry point used by the generated package-manager shims. It
    // must run before clap parsing and before any /citadel initialisation so
    // even a partially set-up system can execute maintainer scripts.
    if raw_args.get(1).map(|a| a.as_str()) == Some("__compat") {
        std::process::exit(compat::dispatch(&raw_args[2..]));
    }

    if has_x && has_help && raw_args.len() <= 3 {
        print_experimental_help();
        return;
    }

    // Parse first: `cit --help` / `cit --version` must not need sudo or /citadel.
    let args = cli::Args::parse();

    // Fastfetch calls this on every shell prompt; it must not initialize
    // /citadel or ask for sudo just to print a number.
    if matches!(&args.command, cli::Commands::Count) {
        println!("{}", install::count_installed_packages());
        return;
    }

    if let Err(e) = citadel::ensure_initialized() {
        eprintln!("error: {}", e);
        std::process::exit(1);
    }

    let experimental = args.experimental;

    match args.command {
        cli::Commands::Search { pattern } => {
            repo::search_packages(&pattern);
        }
        cli::Commands::Install {
            packages,
            repo,
            tier: _,
            deps,
            noconfirm,
            dry_run,
            alt: _,
        } => {
            if !install::install_packages(&packages, repo.as_deref(), &deps, noconfirm, dry_run) {
                std::process::exit(1);
            }
        }
        cli::Commands::Sinstall {
            package,
            repo,
            tier,
            alt,
            noconfirm,
            build_dir,
            keep_build,
            jobs,
            eclass_dir,
            use_flags,
            no_deps,
            prefer_source,
            rebuild,
            cache_dir,
            test,
            manifest,
        } => {
            if !experimental {
                eprintln!(
                    "{} sinstall is experimental. Use {} to enable.",
                    "error:".red().bold(),
                    "-x".yellow().bold()
                );
                std::process::exit(1);
            }
            install::source_install(
                &package,
                repo.as_deref(),
                tier,
                noconfirm,
                alt,
                build_dir.as_deref(),
                keep_build,
                jobs,
                eclass_dir.as_deref(),
                use_flags,
                no_deps,
                prefer_source,
                rebuild,
                cache_dir.as_deref(),
                test,
                manifest.as_deref(),
            );
        }
        cli::Commands::Remove {
            package,
            force,
            noconfirm,
            no_deps,
        } => {
            install::remove_package_cmd(&package, force, noconfirm, no_deps);
        }
        cli::Commands::Upgrade { package, noconfirm } => {
            install::upgrade_package(&package, noconfirm);
        }
        cli::Commands::Update { noconfirm } => {
            install::update_all_packages(noconfirm);
        }
        cli::Commands::List => {
            install::list_installed_packages();
        }
        cli::Commands::Count => {
            println!("{}", install::count_installed_packages());
        }
        cli::Commands::RefreshRepos { repo, force } => {
            repo::refresh_repos(repo.as_deref(), force);
        }
        cli::Commands::Doctor { show } => {
            install::doctor_cmd(show);
        }
        cli::Commands::News {
            package,
            tier,
            limit,
        } => {
            install::news_cmd(package.as_deref(), tier, limit);
        }
        cli::Commands::Essential { action } => {
            install::essential_cmd(action);
        }
        cli::Commands::Build {
            dir,
            manifest,
            output,
        } => {
            let dir = dir.unwrap_or_else(|| ".".to_string());
            if let Err(e) =
                citpkg::build::build_package(&dir, output.as_deref(), manifest.as_deref())
            {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        }
        cli::Commands::BuildInit { name } => {
            if let Err(e) = citpkg::build::init_template(&name) {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        }
        cli::Commands::Autoremove { noconfirm } => {
            install::autoremove(noconfirm);
        }
        cli::Commands::Clean { all } => {
            install::clean_cache(all);
        }
        cli::Commands::Fix => {
            install::fix_interrupted();
        }
        cli::Commands::RegistryRebuild => {
            install::registry_rebuild();
        }
        cli::Commands::GenerateConf => {
            install::generate_conf();
        }
    }
}
