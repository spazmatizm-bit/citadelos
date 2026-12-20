use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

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
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub depends: Vec<String>,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
}

impl Index {
    pub fn load(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|e| e.to_string())?;
        toml::from_str(&content).map_err(|e| format!("parse index.toml: {}", e))
    }

    pub fn find(&self, name: &str) -> Option<&IndexPackage> {
        self.packages.get(name)
    }

    pub fn find_by_provides(&self, name: &str) -> Vec<(&String, &IndexPackage)> {
        self.packages
            .iter()
            .filter(|(_, pkg)| pkg.provides.iter().any(|p| p == name))
            .collect()
    }
}
