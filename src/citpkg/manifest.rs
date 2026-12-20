use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tiers_allow_all_tiers_and_default_to_t3() {
        let tiers = TiersSection::default();
        assert_eq!(tiers.allowed, vec![1, 2, 3, 4, 5]);
        assert_eq!(tiers.default, 3);
    }

    #[test]
    fn missing_tiers_section_uses_t3_default() {
        let manifest: Citpkg = toml::from_str(
            r#"
[package]
name = "demo"
version = "1.0"
"#,
        )
        .unwrap();
        assert!(manifest.tiers.allowed.contains(&3));
        assert_eq!(manifest.tiers.default, 3);
    }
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

fn default_suffix() -> String {
    "local".to_string()
}

fn default_release() -> String {
    "1".to_string()
}
fn default_arch() -> String {
    crate::arch::canonical().to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TiersSection {
    #[serde(default = "default_tiers")]
    pub allowed: Vec<u8>,
    #[serde(default = "default_tier")]
    pub default: u8,
}

fn default_tiers() -> Vec<u8> {
    vec![1, 2, 3, 4, 5]
}
fn default_tier() -> u8 {
    // Legacy manifests may still carry a tier hint; host-merged installs
    // ignore it. Keep the old default so old packages remain readable.
    3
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
}

fn default_mode() -> String {
    "0644".to_string()
}

impl Citpkg {
    pub fn load(path: &str) -> Result<Self, String> {
        let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        toml::from_str(&content).map_err(|e| format!("CITPKG parse: {}", e))
    }

    pub fn save(&self, path: &str) -> Result<(), String> {
        let content = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, content).map_err(|e| e.to_string())
    }
}
