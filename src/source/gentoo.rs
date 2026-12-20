//! Gentoo ebuild tree access.
//!
//! A source repository can either be a local Portage tree (`path = …`) or a
//! remote tree.  For remote trees CIT fetches a single package directory:
//! the ebuild, its `Manifest`, and any `files/` payloads.  The ebuild driver
//! then verifies distfiles against the Manifest as usual.
//!
//! Only the parts of Portage that an individual ebuild needs are supported:
//! ebuilds, eclasses and distfiles.  Profiles, slots, news and `emerge
//! --sync` are deliberately out of scope.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::vercmp;

#[derive(Debug, Clone)]
pub struct GentooPackage {
    pub category: String,
    pub name: String,
    pub version: String,
    pub revision: String,
    /// Local ebuild path, when the tree is local.
    pub ebuild: Option<PathBuf>,
}

impl GentooPackage {
    pub fn full_version(&self) -> String {
        if self.revision.is_empty() || self.revision == "r0" {
            self.version.clone()
        } else {
            format!("{}-{}", self.version, self.revision)
        }
    }
}

#[derive(Deserialize)]
struct GhEntry {
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

pub struct GentooRepo {
    base: String,
    tree: Option<PathBuf>,
}

impl GentooRepo {
    pub fn new(base: &str, tree: Option<&str>) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            tree: tree.map(PathBuf::from),
        }
    }

    pub fn local_tree(&self) -> Option<&Path> {
        self.tree.as_deref().filter(|p| p.is_dir())
    }

    /// Resolve `hello`, `app-misc/hello` or `=app-misc/hello-2.12.3` to the
    /// newest matching ebuild.
    pub fn resolve(&self, atom: &str) -> Result<GentooPackage, String> {
        let atom = atom.trim_start_matches(['=', '>', '<', '~']);
        let atom = atom.split('[').next().unwrap_or(atom);
        let atom = atom.split(':').next().unwrap_or(atom);

        let (category, name) = if let Some((category, rest)) = atom.split_once('/') {
            // Strip a version from the atom if one was supplied.
            (category.to_string(), strip_version(rest))
        } else {
            let category = self.find_category(atom)?;
            (category, atom.to_string())
        };

        if let Some(tree) = self.local_tree() {
            return resolve_local(tree, &category, &name);
        }

        let entries = self.list_dir(&category, &name)?;
        let mut best: Option<(String, String)> = None;
        let prefix = format!("{}-", name);
        for entry in entries {
            if entry.kind != "file" || !entry.name.ends_with(".ebuild") {
                continue;
            }
            let stem = entry.name.trim_end_matches(".ebuild");
            let Some(rest) = stem.strip_prefix(&prefix) else {
                continue;
            };
            let (version, revision) = split_version(rest);
            let candidate = format!("{}-{}", version, revision);
            let newer = match &best {
                None => true,
                Some((v, r)) => {
                    vercmp::compare(&candidate, &format!("{}-{}", v, r))
                        == std::cmp::Ordering::Greater
                }
            };
            if newer {
                best = Some((version, revision));
            }
        }

        let (version, revision) =
            best.ok_or_else(|| format!("no ebuilds found for {}/{}", category, name))?;
        Ok(GentooPackage {
            category,
            name,
            version,
            revision,
            ebuild: None,
        })
    }

    /// Download a package directory into `dest` and return the ebuild path.
    pub fn fetch(&self, pkg: &GentooPackage, dest: &Path) -> Result<PathBuf, String> {
        if let Some(local) = &pkg.ebuild {
            if local.is_file() {
                return Ok(local.clone());
            }
        }

        if let Some(tree) = self.local_tree() {
            let dir = tree.join(&pkg.category).join(&pkg.name);
            let ebuild = dir.join(format!("{}-{}.ebuild", pkg.name, pkg.full_version()));
            if ebuild.is_file() {
                return Ok(ebuild);
            }
        }

        let dir = dest.join(&pkg.category).join(&pkg.name);
        if dir.exists() {
            fs::remove_dir_all(&dir)
                .map_err(|e| format!("cannot clear {}: {}", dir.display(), e))?;
        }
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;

        let ebuild_name = format!("{}-{}.ebuild", pkg.name, pkg.full_version());
        let ebuild_path = dir.join(&ebuild_name);
        self.download(
            &format!(
                "{}/plain/{}/{}/{}",
                self.base, pkg.category, pkg.name, ebuild_name
            ),
            &ebuild_path,
        )?;

        // Manifest is optional for packages with no distfiles, but usually
        // present and required for verification.
        let manifest_url = format!("{}/plain/{}/{}/Manifest", self.base, pkg.category, pkg.name);
        let manifest_path = dir.join("Manifest");
        if let Ok(()) = self.download(&manifest_url, &manifest_path) {
            // ok
        } else {
            let _ = fs::remove_file(&manifest_path);
        }

        // `files/` payloads (patches, service files, …).
        if let Ok(entries) = self.list_dir(&pkg.category, &format!("{}/files", pkg.name)) {
            let files_dir = dir.join("files");
            fs::create_dir_all(&files_dir).map_err(|e| e.to_string())?;
            for entry in entries {
                if entry.kind != "file" {
                    continue;
                }
                let url = format!(
                    "{}/plain/{}/{}/files/{}",
                    self.base, pkg.category, pkg.name, entry.name
                );
                self.download(&url, &files_dir.join(&entry.name))?;
            }
        }

        Ok(ebuild_path)
    }

    /// Fetch an eclass into `dest/<name>.eclass`, returning its path.
    pub fn fetch_eclass(&self, name: &str, dest: &Path) -> Result<PathBuf, String> {
        fs::create_dir_all(dest).map_err(|e| e.to_string())?;
        let path = dest.join(format!("{}.eclass", name));
        self.download(
            &format!("{}/plain/eclass/{}.eclass", self.base, name),
            &path,
        )?;
        Ok(path)
    }

    fn download(&self, url: &str, dest: &Path) -> Result<(), String> {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        crate::fetch::download_file(url, &dest.to_string_lossy(), &dest.to_string_lossy())
    }

    /// Find the category for a bare package name using packages.gentoo.org.
    fn find_category(&self, name: &str) -> Result<String, String> {
        if let Some(tree) = self.local_tree() {
            if let Ok(categories) = fs::read_dir(tree) {
                for entry in categories.flatten() {
                    let category = entry.file_name().to_string_lossy().to_string();
                    if entry.path().join(name).is_dir() {
                        return Ok(category);
                    }
                }
            }
        }

        let url = format!(
            "https://packages.gentoo.org/packages/search?q={}",
            urlencode(name)
        );
        let html = crate::fetch::get_string(&url)?;
        for marker in ["/packages/", "packages/"] {
            let mut rest = html.as_str();
            while let Some(idx) = rest.find(marker) {
                rest = &rest[idx + marker.len()..];
                let Some((category, tail)) = rest.split_once('/') else {
                    continue;
                };
                if !tail.starts_with(name) {
                    continue;
                }
                let after = &tail[name.len()..];
                if (after.starts_with('"') || after.starts_with('<') || after.starts_with('/'))
                    && !category.is_empty()
                    && category
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-')
                {
                    return Ok(category.to_string());
                }
            }
        }
        Err(format!("'{}' was not found in the Gentoo tree", name))
    }

    /// List one directory in the remote tree.
    fn list_dir(&self, category: &str, name: &str) -> Result<Vec<GhEntry>, String> {
        if let Some(tree) = self.local_tree() {
            let dir = tree.join(category).join(name);
            let mut out = Vec::new();
            for entry in fs::read_dir(&dir)
                .map_err(|e| format!("cannot read {}: {}", dir.display(), e))?
                .flatten()
            {
                let kind = if entry.path().is_dir() { "dir" } else { "file" };
                out.push(GhEntry {
                    name: entry.file_name().to_string_lossy().to_string(),
                    kind: kind.to_string(),
                });
            }
            return Ok(out);
        }

        match self.list_github(category, name) {
            Ok(entries) => Ok(entries),
            Err(github_error) => self
                .list_gitweb(category, name)
                .map_err(|gitweb_error| format!("{}; {}", github_error, gitweb_error)),
        }
    }

    /// Directory listing through the GitHub mirror's JSON API.
    fn list_github(&self, category: &str, name: &str) -> Result<Vec<GhEntry>, String> {
        let (owner, repo) = github_repo(&self.base)?;
        let url = format!(
            "https://api.github.com/repos/{}/{}/contents/{}/{}",
            owner, repo, category, name
        );
        let body = crate::fetch::get_string(&url)?;
        serde_json::from_str(&body).map_err(|e| format!("cannot parse Gentoo tree listing: {}", e))
    }

    /// Directory listing by scraping gitweb's HTML, used when the GitHub
    /// mirror is unavailable or rate-limited.
    fn list_gitweb(&self, category: &str, name: &str) -> Result<Vec<GhEntry>, String> {
        let url = format!("{}/tree/{}/{}", self.base, category, name);
        let html = crate::fetch::get_string(&url)?;
        let entries = parse_gitweb_entries(&html, category, name);
        if entries.is_empty() {
            return Err(format!("no directory listing at {}", url));
        }
        Ok(entries)
    }
}

fn parse_gitweb_entries(html: &str, category: &str, name: &str) -> Vec<GhEntry> {
    let marker = format!("/tree/{}/{}/", category, name);
    let mut entries = Vec::new();
    for line in html.lines() {
        if !line.contains("ls-blob") && !line.contains("ls-dir") {
            continue;
        }
        let Some(href_pos) = line.find("href='") else {
            continue;
        };
        let rest = &line[href_pos + 6..];
        let Some(end) = rest.find('\'') else {
            continue;
        };
        let href = &rest[..end];
        let Some(idx) = href.find(&marker) else {
            continue;
        };
        let entry = &href[idx + marker.len()..];
        let entry = entry.split(['/', '?', '#']).next().unwrap_or(entry);
        if entry.is_empty() {
            continue;
        }
        entries.push(GhEntry {
            name: entry.to_string(),
            kind: if line.contains("ls-dir") {
                "dir"
            } else {
                "file"
            }
            .to_string(),
        });
    }
    entries
}

fn github_repo(base: &str) -> Result<(&'static str, &'static str), String> {
    // The Gentoo gitweb tree is mirrored to GitHub; use the mirror for
    // directory listings (gitweb has no JSON API).
    if base.contains("gentoo.org") {
        Ok(("gentoo-mirror", "gentoo"))
    } else {
        Err(format!(
            "cannot list remote Gentoo tree at {} (only gitweb.gentoo.org is supported)",
            base
        ))
    }
}

fn resolve_local(tree: &Path, category: &str, name: &str) -> Result<GentooPackage, String> {
    let dir = tree.join(category).join(name);
    let mut best: Option<(String, String, PathBuf)> = None;
    let prefix = format!("{}-", name);
    for entry in fs::read_dir(&dir)
        .map_err(|e| format!("cannot read {}: {}", dir.display(), e))?
        .flatten()
    {
        let file = entry.file_name().to_string_lossy().to_string();
        let Some(stem) = file.strip_suffix(".ebuild") else {
            continue;
        };
        let Some(rest) = stem.strip_prefix(&prefix) else {
            continue;
        };
        let (version, revision) = split_version(rest);
        let candidate = format!("{}-{}", version, revision);
        let newer = match &best {
            None => true,
            Some((v, r, _)) => {
                vercmp::compare(&candidate, &format!("{}-{}", v, r)) == std::cmp::Ordering::Greater
            }
        };
        if newer {
            best = Some((version, revision, entry.path()));
        }
    }

    let (version, revision, ebuild) =
        best.ok_or_else(|| format!("no ebuilds found for {}/{}", category, name))?;
    Ok(GentooPackage {
        category: category.to_string(),
        name: name.to_string(),
        version,
        revision,
        ebuild: Some(ebuild),
    })
}

fn strip_version(name: &str) -> String {
    let bytes = name.as_bytes();
    for i in (1..bytes.len()).rev() {
        if bytes[i] == b'-' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
            return name[..i].to_string();
        }
    }
    name.to_string()
}

fn split_version(rest: &str) -> (String, String) {
    match rest.rfind("-r") {
        Some(idx) => {
            let digits = &rest[idx + 2..];
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                (rest[..idx].to_string(), rest[idx + 1..].to_string())
            } else {
                (rest.to_string(), "r0".to_string())
            }
        }
        None => (rest.to_string(), "r0".to_string()),
    }
}

/// Eclass names referenced by `inherit` statements.
///
/// This is a static scan: ebuilds that compute eclass names dynamically are
/// rejected by the ebuild driver when the eclass cannot be found.
pub fn inherits(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("inherit ") else {
            continue;
        };
        let rest = rest.split('#').next().unwrap_or(rest);
        for token in rest.split_whitespace() {
            let token = token.trim_matches(['"', '\'']);
            if token.is_empty()
                || token.contains('$')
                || token.contains('`')
                || token.contains('(')
                || token.starts_with('-')
            {
                continue;
            }
            if !out.iter().any(|n| n == token) {
                out.push(token.to_string());
            }
        }
    }
    out
}

/// Recursively fetch eclasses missing from `dest`, starting at `ebuild`.
///
/// Bundled eclasses are left alone: the ebuild driver prefers its bundled
/// copies, so only genuinely missing eclasses are downloaded.
pub fn fetch_missing_eclasses(
    repo: &GentooRepo,
    ebuild: &Path,
    dest: &Path,
    bundled: &Path,
) -> Result<Vec<String>, String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut fetched = Vec::new();
    let mut queue = Vec::new();

    let content = fs::read_to_string(ebuild)
        .map_err(|e| format!("cannot read ebuild {}: {}", ebuild.display(), e))?;
    queue.extend(inherits(&content));

    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if dest.join(format!("{}.eclass", name)).is_file() {
            continue;
        }
        if bundled.join(format!("{}.eclass", name)).is_file() {
            continue;
        }
        let path = repo.fetch_eclass(&name, dest)?;
        fetched.push(name);
        if let Ok(content) = fs::read_to_string(&path) {
            queue.extend(inherits(&content));
        }
    }
    Ok(fetched)
}

fn urlencode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inherit_lines() {
        assert_eq!(
            inherits("EAPI=8\ninherit cmake toolchain-funcs\ninherit \"foo\"\n# inherit no\n"),
            vec!["cmake", "toolchain-funcs", "foo"]
        );
        assert!(inherits("inherit $(get_something)").is_empty());
    }

    #[test]
    fn parses_gitweb_directory_listing() {
        let html = r#"
<tr><td class='ls-mode'>-rw-r--r--</td><td><a class='ls-blob ebuild' href='/repo/gentoo.git/tree/app-misc/hello/hello-2.12.3.ebuild'>hello-2.12.3.ebuild</a></td></tr>
<tr><td class='ls-mode'>drwxr-xr-x</td><td><a class='ls-dir' href='/repo/gentoo.git/tree/app-misc/hello/files'>files</a></td></tr>
"#;
        let entries = parse_gitweb_entries(html, "app-misc", "hello");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "hello-2.12.3.ebuild");
        assert_eq!(entries[0].kind, "file");
        assert_eq!(entries[1].name, "files");
        assert_eq!(entries[1].kind, "dir");
    }

    #[test]
    fn splits_versions_and_revisions() {
        assert_eq!(
            split_version("2.12.3"),
            ("2.12.3".to_string(), "r0".to_string())
        );
        assert_eq!(
            split_version("2.12.3-r2"),
            ("2.12.3".to_string(), "r2".to_string())
        );
        assert_eq!(strip_version("hello-2.12.3"), "hello");
        assert_eq!(strip_version("libfoo2-1.0-r1"), "libfoo2");
    }
}
