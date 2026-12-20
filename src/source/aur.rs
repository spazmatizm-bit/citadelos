//! Arch User Repository access.
//!
//! AUR has no binary packages: it publishes PKGBUILDs through git.  CIT uses
//! the RPC interface for search/metadata and clones the package repository
//! (or downloads its snapshot tarball) for the recipe itself.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use super::clean_aur_atom;

#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize, Default)]
pub struct AurPackage {
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "PackageBase", default)]
    pub package_base: String,
    #[serde(rename = "Version", default)]
    pub version: String,
    #[serde(rename = "Description", default)]
    pub description: String,
    #[serde(rename = "URL", default)]
    pub url: String,
    #[serde(rename = "License", default)]
    pub license: Vec<String>,
    #[serde(rename = "Depends", default)]
    pub depends: Vec<String>,
    #[serde(rename = "MakeDepends", default)]
    pub make_depends: Vec<String>,
    #[serde(rename = "CheckDepends", default)]
    pub check_depends: Vec<String>,
    #[serde(rename = "Provides", default)]
    pub provides: Vec<String>,
    #[serde(rename = "Conflicts", default)]
    pub conflicts: Vec<String>,
    #[serde(rename = "Maintainer", default)]
    pub maintainer: Option<String>,
    #[serde(rename = "OutOfDate", default)]
    pub out_of_date: Option<i64>,
}

impl AurPackage {
    /// Every dependency that can be built, runtime first.
    pub fn all_dependencies(&self) -> Vec<String> {
        let mut deps = Vec::new();
        for raw in self
            .depends
            .iter()
            .chain(self.make_depends.iter())
            .chain(self.check_depends.iter())
        {
            if let Some(dep) = clean_aur_atom(raw) {
                if !deps.contains(&dep) {
                    deps.push(dep);
                }
            }
        }
        deps
    }
}

#[derive(Deserialize)]
struct RpcResponse {
    #[serde(default)]
    results: Vec<AurPackage>,
}

pub struct AurRepo {
    base: String,
}

impl AurRepo {
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
        }
    }

    /// Look up one or more exact package names.
    pub fn info(&self, names: &[String]) -> Result<Vec<AurPackage>, String> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut url = format!("{}/rpc/v5/info", self.base);
        for (i, name) in names.iter().enumerate() {
            url.push(if i == 0 { '?' } else { '&' });
            url.push_str("arg[]=");
            url.push_str(&urlencode(name));
        }
        let body = crate::fetch::get_string(&url)?;
        let response: RpcResponse =
            serde_json::from_str(&body).map_err(|e| format!("AUR returned invalid JSON: {}", e))?;
        Ok(response.results)
    }

    /// Resolve a package name, following `provides` when the exact name is
    /// missing (AUR packages often provide a virtual or renamed name).
    pub fn resolve(&self, name: &str) -> Result<AurPackage, String> {
        let results = self.info(&[name.to_string()])?;
        if let Some(pkg) = results.into_iter().next() {
            return Ok(pkg);
        }

        // A dependency may be provided by another AUR package.
        let body = crate::fetch::get_string(&format!(
            "{}/rpc/v5/search/{}?by=provides",
            self.base,
            urlencode(name)
        ))?;
        let response: RpcResponse =
            serde_json::from_str(&body).map_err(|e| format!("AUR returned invalid JSON: {}", e))?;
        response
            .results
            .into_iter()
            .next()
            .ok_or_else(|| format!("'{}' was not found in the AUR", name))
    }

    /// Fetch the recipe for a package into `dest`.
    ///
    /// The git clone is preferred because snapshots have been unreliable from
    /// some networks; the tarball is a fallback.
    pub fn fetch(&self, pkg: &AurPackage, dest: &Path) -> Result<PathBuf, String> {
        if dest.exists() {
            fs::remove_dir_all(dest)
                .map_err(|e| format!("cannot clear {}: {}", dest.display(), e))?;
        }
        let base = if pkg.package_base.is_empty() {
            &pkg.name
        } else {
            &pkg.package_base
        };

        let clone_url = format!("{}/{}.git", self.base, base);
        let status = Command::new("git")
            .arg("clone")
            .arg("--depth")
            .arg("1")
            .arg(&clone_url)
            .arg(dest)
            .status();
        if matches!(status, Ok(s) if s.success()) {
            return Ok(dest.to_path_buf());
        }

        // Fallback: snapshot tarball.
        let _ = fs::remove_dir_all(dest);
        let tarball = dest.with_extension("tar.gz");
        let url = format!("{}/cgit/aur.git/snapshot/{}.tar.gz", self.base, base);
        crate::fetch::download_file(&url, &tarball.to_string_lossy(), base)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::create_dir_all(dest).map_err(|e| e.to_string())?;
        let status = Command::new("tar")
            .arg("-xzf")
            .arg(&tarball)
            .arg("-C")
            .arg(dest)
            .arg("--strip-components=1")
            .status()
            .map_err(|e| format!("cannot extract AUR snapshot: {}", e))?;
        let _ = fs::remove_file(&tarball);
        if !status.success() {
            return Err(format!("cannot extract AUR snapshot for {}", base));
        }
        Ok(dest.to_path_buf())
    }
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
    fn parses_rpc_response() {
        let json = r#"{"resultcount":1,"results":[{
            "Name":"hello","PackageBase":"hello","Version":"2.12.3-1",
            "Description":"Prints Hello World","URL":"https://www.gnu.org/software/hello/",
            "License":["GPL"],"Depends":["glibc"],"MakeDepends":["gcc"],
            "CheckDepends":[],"Provides":[],"Conflicts":[]}]}"#;
        let response: RpcResponse = serde_json::from_str(json).unwrap();
        assert_eq!(response.results.len(), 1);
        assert_eq!(response.results[0].name, "hello");
        assert_eq!(response.results[0].all_dependencies(), vec!["glibc", "gcc"]);
    }

    #[test]
    fn encodes_names() {
        assert_eq!(urlencode("gtk+"), "gtk%2B");
    }
}
