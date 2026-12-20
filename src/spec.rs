use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct ImageSpec {
    pub packages: PackagesSection,
    pub kernel: Option<KernelSection>,
    pub files: Option<BTreeMap<String, String>>,
    /// Native repositories declared by an image spec. `citstrap` uses these
    /// when installing a spec directly, so a spec is self-contained.
    #[serde(default)]
    pub repos: BTreeMap<String, RepoSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepoSpec {
    pub url: String,
    #[serde(default = "default_repo_kind", rename = "type")]
    pub kind: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub suite: Option<String>,
    #[serde(default)]
    pub distro: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

fn default_repo_kind() -> String {
    "arch".to_string()
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct PackagesSection {
    pub base: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KernelSection {
    pub package: Option<String>,
}

impl ImageSpec {
    pub fn load(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read spec file {}: {}", path.display(), e))?;
        let spec: Self = toml::from_str(&content)
            .map_err(|e| format!("failed to parse spec file {}: {}", path.display(), e))?;
        Ok(spec)
    }

    pub fn requested_packages(&self) -> impl Iterator<Item = &String> {
        self.packages.base.iter()
    }
}
