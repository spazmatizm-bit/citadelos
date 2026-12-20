use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoConfig {
    pub name: String,
    pub url: String,
    #[serde(rename = "type")]
    pub repo_type: String,
    pub enabled: Option<bool>,
    pub suite: Option<String>,
    pub distro: Option<String>,
    pub version: Option<String>,
}

/// A source repository used by `cit sinstall`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRepoConfig {
    pub name: String,
    pub url: String,
    #[serde(rename = "type")]
    pub source_type: String,
    pub enabled: Option<bool>,
    /// Local Portage tree (for `type = gentoo`).
    pub path: Option<String>,
    /// Git branch/tag to clone (for git-backed repositories).
    pub branch: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    pub repos: Vec<RepoConfig>,
    #[serde(default)]
    pub sources: Vec<SourceRepoConfig>,
}

impl Config {
    pub fn load() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        let config_path = format!("{}/.cit.conf", home);

        if !Path::new(&config_path).exists() {
            // The defaults are fully usable, so this is informational. Warn
            // once per process instead of once per subsystem that loads config.
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                eprintln!("Config file not found at {}, using defaults", config_path);
            });
            return Self::defaults();
        }

        let content = fs::read_to_string(&config_path).unwrap_or_default();
        Self::parse(&content)
    }

    /// Parse the `.cit.conf` format.
    ///
    /// The format is a small INI dialect (`[repo/name]` + `key = value`), not TOML,
    /// because repository names legitimately contain a `/` (`[arch/core]`).
    pub fn parse(content: &str) -> Self {
        let mut repos = Vec::new();
        let mut sources = Vec::new();
        let mut current_repo: Option<RepoConfig> = None;
        let mut current_source: Option<SourceRepoConfig> = None;

        for line in content.lines() {
            let line = strip_inline_comment(line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if line.starts_with('[') && line.ends_with(']') {
                if let Some(repo) = current_repo.take() {
                    repos.push(repo);
                }
                if let Some(source) = current_source.take() {
                    sources.push(source);
                }

                let name = line[1..line.len() - 1].trim().to_string();
                if let Some(source_name) = name.strip_prefix("source/") {
                    current_source = Some(SourceRepoConfig {
                        name: source_name.to_string(),
                        url: String::new(),
                        source_type: String::new(),
                        enabled: Some(true),
                        path: None,
                        branch: None,
                    });
                } else {
                    current_repo = Some(RepoConfig {
                        name,
                        url: String::new(),
                        repo_type: String::new(),
                        enabled: Some(true),
                        suite: None,
                        distro: None,
                        version: None,
                    });
                }
                continue;
            }

            if let Some(ref mut repo) = current_repo {
                if let Some((key, value)) = line.split_once('=') {
                    let key = key.trim();
                    let value = unquote(value.trim());

                    match key {
                        "url" => repo.url = value.to_string(),
                        "type" => repo.repo_type = value.to_string(),
                        "enabled" => {
                            let enabled = matches!(
                                value.to_ascii_lowercase().as_str(),
                                "1" | "true" | "yes" | "on" | "enabled"
                            );
                            repo.enabled = Some(enabled);
                        }
                        "suite" => repo.suite = Some(value.to_string()),
                        "distro" => repo.distro = Some(value.to_string()),
                        "version" => repo.version = Some(value.to_string()),
                        _ => {}
                    }
                }
            } else if let Some(ref mut source) = current_source {
                if let Some((key, value)) = line.split_once('=') {
                    let key = key.trim();
                    let value = unquote(value.trim());

                    match key {
                        "url" => source.url = value.to_string(),
                        "type" => source.source_type = value.to_string(),
                        "enabled" => {
                            let enabled = matches!(
                                value.to_ascii_lowercase().as_str(),
                                "1" | "true" | "yes" | "on" | "enabled"
                            );
                            source.enabled = Some(enabled);
                        }
                        "path" | "tree" => source.path = Some(value.to_string()),
                        "branch" => source.branch = Some(value.to_string()),
                        _ => {}
                    }
                }
            }
        }

        if let Some(repo) = current_repo {
            repos.push(repo);
        }
        if let Some(source) = current_source {
            sources.push(source);
        }

        // A repository without a URL or type can never be loaded; drop it.
        repos.retain(|repo| {
            !repo.name.is_empty() && !repo.url.is_empty() && !repo.repo_type.is_empty()
        });

        // A source repository may use a local tree only; supply the canonical
        // URL for the known types so eclass/distfile fetches still work.
        for source in &mut sources {
            if source.url.is_empty() {
                source.url = match source.source_type.as_str() {
                    "aur" => "https://aur.archlinux.org".to_string(),
                    "gentoo" => "https://gitweb.gentoo.org/repo/gentoo.git".to_string(),
                    _ => String::new(),
                };
            }
        }
        sources.retain(|source| {
            !source.name.is_empty()
                && !source.source_type.is_empty()
                && (!source.url.is_empty() || source.path.is_some())
        });

        Self { repos, sources }
    }

    /// Repositories every new installation starts with.
    ///
    /// These are the upstream distributions CitadelOS builds on, chosen so a
    /// fresh `cit` can install a working system without pointing at a private
    /// Citadel repository first.
    pub fn default_repos() -> Vec<RepoConfig> {
        let arch = crate::arch::arch();
        let repo = |name: &str, url: String, repo_type: &str, suite: Option<&str>, distro: &str| {
            RepoConfig {
                name: name.to_string(),
                url,
                repo_type: repo_type.to_string(),
                enabled: Some(true),
                suite: suite.map(str::to_string),
                distro: Some(distro.to_string()),
                version: None,
            }
        };

        vec![
            repo(
                "arch/core",
                format!("https://geo.mirror.pkgbuild.com/core/os/{}", arch),
                "arch",
                None,
                "arch",
            ),
            repo(
                "arch/extra",
                format!("https://geo.mirror.pkgbuild.com/extra/os/{}", arch),
                "arch",
                None,
                "arch",
            ),
            repo(
                "arch/multilib",
                format!("https://geo.mirror.pkgbuild.com/multilib/os/{}", arch),
                "arch",
                None,
                "arch",
            ),
            repo(
                "cachyos/cachyos",
                "https://mirror.cachyos.org/repo/x86_64/cachyos".to_string(),
                "arch",
                None,
                "cachyos",
            ),
            repo(
                "fedora/43",
                "https://mirrors.kernel.org/fedora/releases/43/Everything/x86_64/os".to_string(),
                "rpm",
                None,
                "fedora",
            ),
            repo(
                "rpmfusion/free",
                "https://download1.rpmfusion.org/free/fedora/releases/43/Everything/x86_64/os"
                    .to_string(),
                "rpm",
                None,
                "rpmfusion",
            ),
            repo(
                "rpmfusion/nonfree",
                "https://download1.rpmfusion.org/nonfree/fedora/releases/43/Everything/x86_64/os"
                    .to_string(),
                "rpm",
                None,
                "rpmfusion",
            ),
        ]
    }

    fn defaults() -> Self {
        Self {
            repos: Self::default_repos(),
            sources: vec![
                SourceRepoConfig {
                    name: "aur".to_string(),
                    url: "https://aur.archlinux.org".to_string(),
                    source_type: "aur".to_string(),
                    enabled: Some(true),
                    path: None,
                    branch: None,
                },
                SourceRepoConfig {
                    name: "gentoo".to_string(),
                    url: "https://gitweb.gentoo.org/repo/gentoo.git".to_string(),
                    source_type: "gentoo".to_string(),
                    enabled: Some(true),
                    path: None,
                    branch: None,
                },
            ],
        }
    }
}

/// Remove a trailing `# comment` (but keep `#` inside URLs/fragments).
fn strip_inline_comment(line: &str) -> &str {
    let line = line.trim();
    match line.find('#') {
        Some(i) if i == 0 || line[..i].ends_with(char::is_whitespace) => line[..i].trim(),
        _ => line,
    }
}

fn unquote(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &value[1..value.len() - 1];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repositories() {
        let cfg = Config::parse(
            r#"
# comment
[arch/core]
url = https://example.org/arch/core
type = arch
enabled = 1

[debian/stable]
url = "https://example.org/debian"
type = deb
suite = stable
enabled = no
"#,
        );

        assert_eq!(cfg.repos.len(), 2);
        assert_eq!(cfg.repos[0].name, "arch/core");
        assert_eq!(cfg.repos[0].url, "https://example.org/arch/core");
        assert_eq!(cfg.repos[0].enabled, Some(true));
        assert_eq!(cfg.repos[1].suite.as_deref(), Some("stable"));
        assert_eq!(cfg.repos[1].enabled, Some(false));
    }

    #[test]
    fn ignores_incomplete_repositories() {
        let cfg = Config::parse("[broken]\nurl = https://example.org\n");
        assert!(cfg.repos.is_empty());

        let cfg = Config::parse("[broken]\ntype = arch\n");
        assert!(cfg.repos.is_empty());
    }

    #[test]
    fn parses_source_repositories() {
        let cfg = Config::parse(
            r#"
[source/aur]
url = https://aur.archlinux.org
type = aur
enabled = 1

[source/gentoo]
url = https://gitweb.gentoo.org/repo/gentoo.git
type = gentoo
path = /var/db/repos/gentoo
branch = stable
enabled = no
"#,
        );

        assert_eq!(cfg.sources.len(), 2);
        assert_eq!(cfg.sources[0].name, "aur");
        assert_eq!(cfg.sources[0].source_type, "aur");
        assert_eq!(cfg.sources[1].name, "gentoo");
        assert_eq!(cfg.sources[1].path.as_deref(), Some("/var/db/repos/gentoo"));
        assert_eq!(cfg.sources[1].branch.as_deref(), Some("stable"));
        assert_eq!(cfg.sources[1].enabled, Some(false));

        let cfg = Config::parse("[source/local]\ntype = gentoo\npath = /var/db/repos/gentoo\n");
        assert_eq!(cfg.sources.len(), 1);
        assert_eq!(
            cfg.sources[0].url,
            "https://gitweb.gentoo.org/repo/gentoo.git"
        );
        assert_eq!(cfg.sources[0].path.as_deref(), Some("/var/db/repos/gentoo"));
    }

    #[test]
    fn strips_inline_comments_but_keeps_fragments() {
        assert_eq!(strip_inline_comment("enabled = 1 # yes"), "enabled = 1");
        assert_eq!(
            strip_inline_comment("url = https://example.org/a#frag"),
            "url = https://example.org/a#frag"
        );
    }

    #[test]
    fn unquotes_values() {
        assert_eq!(unquote("\"hello\""), "hello");
        assert_eq!(unquote("'hello'"), "hello");
        assert_eq!(unquote("hello"), "hello");
    }
}
