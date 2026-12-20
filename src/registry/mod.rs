use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileEntry {
    pub ts: u64,
    pub path: String,
    pub pkg: String,
    pub version: String,
    pub repo: String,
    #[serde(default)]
    pub tier: u8,
    pub hash: String,
    pub is_symlink: bool,
    pub symlink_target: Option<String>,
    pub size: u64,
    /// Set on tombstone records written when a package is removed.
    #[serde(default)]
    pub removed: bool,
    /// For `--alt` installs: path of the pre-existing host file this package
    /// replaced. Removal restores it instead of leaving the host without it.
    #[serde(default)]
    pub backup_path: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PackageEntry {
    pub name: String,
    pub version: String,
    pub repo: String,
    #[serde(default)]
    pub tier: u8,
    pub path: String,
    pub installed_at: u64,
    #[serde(default = "default_reason")]
    pub reason: String,
    /// True for host-merged installs, which place files directly in the live
    /// filesystem instead of a legacy `/citadel/tN` tree.
    #[serde(default)]
    pub alt: bool,
}

fn default_reason() -> String {
    "explicit".to_string()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EssentialConfig {
    #[serde(default)]
    pub packages: std::collections::BTreeMap<String, u8>,
    #[serde(default)]
    pub alternatives: std::collections::BTreeMap<String, AlternativeGroup>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AlternativeGroup {
    pub packages: Vec<String>,
    #[serde(default)]
    pub system_paths: Vec<String>,
}

pub struct Registry {
    files_path: PathBuf,
    packages_path: PathBuf,
    journal_path: PathBuf,
    backups_dir: PathBuf,
}

fn now_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Append one JSON line with a single write so concurrent installs cannot
/// interleave halves of two different records.
fn append_json_line(path: &Path, line: &str) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let mut buf = String::with_capacity(line.len() + 1);
    buf.push_str(line);
    buf.push('\n');
    f.write_all(buf.as_bytes()).map_err(|e| e.to_string())
}

impl Registry {
    pub fn open() -> Self {
        let files_path = PathBuf::from("/citadel/registry/files.db");
        let packages_path = PathBuf::from("/citadel/registry/packages.db");
        let journal_path = PathBuf::from("/citadel/registry/journal.jsonl");
        let backups_dir = PathBuf::from("/citadel/backups");

        let _ = fs::create_dir_all("/citadel/registry");
        let _ = fs::create_dir_all(&backups_dir);

        Self {
            files_path,
            packages_path,
            journal_path,
            backups_dir,
        }
    }

    pub fn record_file(&self, mut entry: FileEntry) -> Result<(), String> {
        if entry.ts == 0 {
            entry.ts = now_ts();
        }
        let line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        append_json_line(&self.files_path, &line)
    }

    pub fn record_package(&self, mut entry: PackageEntry) -> Result<(), String> {
        if entry.installed_at == 0 {
            entry.installed_at = now_ts();
        }
        let line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        append_json_line(&self.packages_path, &line)
    }

    /// Tombstone a package in `packages.db` so registry-driven features
    /// (autoremove, doctor, queriess) stop treating it as installed.
    pub fn record_package_removed(&self, entry: &PackageEntry) -> Result<(), String> {
        let tombstone = PackageEntry {
            name: entry.name.clone(),
            version: entry.version.clone(),
            repo: entry.repo.clone(),
            tier: entry.tier,
            path: entry.path.clone(),
            installed_at: now_ts(),
            reason: "removed".to_string(),
            alt: entry.alt,
        };
        self.record_package(tombstone)
    }

    pub fn journal(
        &self,
        action: &str,
        pkg: &str,
        version: &str,
        repo: &str,
        tier: u8,
        path: &str,
    ) -> Result<(), String> {
        let entry = serde_json::json!({
            "ts": now_ts(),
            "action": action,
            "pkg": pkg,
            "version": version,
            "repo": repo,
            "tier": tier,
            "path": path,
        });
        let line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        append_json_line(&self.journal_path, &line)
    }

    pub fn read_files(&self) -> Vec<FileEntry> {
        let content = match fs::read_to_string(&self.files_path) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        content
            .lines()
            .filter_map(|line| serde_json::from_str::<FileEntry>(line).ok())
            .collect()
    }

    pub fn read_packages(&self) -> Vec<PackageEntry> {
        let content = match fs::read_to_string(&self.packages_path) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        content
            .lines()
            .filter_map(|line| serde_json::from_str::<PackageEntry>(line).ok())
            .collect()
    }

    /// The registry is an append-only log. This collapses it to the newest
    /// record per file path and drops tombstoned (removed) entries.
    pub fn current_files(&self) -> Vec<FileEntry> {
        let mut latest: std::collections::HashMap<String, FileEntry> =
            std::collections::HashMap::new();
        for entry in self.read_files() {
            latest
                .entry(entry.path.clone())
                .and_modify(|e| {
                    if entry.ts >= e.ts {
                        *e = entry.clone();
                    }
                })
                .or_insert(entry);
        }
        latest.into_values().filter(|e| !e.removed).collect()
    }

    /// Newest record per package name, with removed packages filtered out.
    pub fn latest_packages(&self) -> std::collections::HashMap<String, PackageEntry> {
        latest_packages(self.read_packages())
    }

    /// Packages that are currently installed, newest record per name.
    pub fn installed_packages(&self) -> Vec<PackageEntry> {
        self.latest_packages().into_values().collect()
    }

    pub fn check_conflict(&self, path: &Path) -> Option<FileEntry> {
        let path_str = path.to_string_lossy().to_string();
        self.current_files()
            .into_iter()
            .find(|f| f.path == path_str)
    }

    pub fn files_of(&self, pkg: &str) -> Vec<FileEntry> {
        let mut latest: std::collections::HashMap<String, FileEntry> =
            std::collections::HashMap::new();
        for f in self.read_files() {
            if f.pkg != pkg {
                continue;
            }
            latest
                .entry(f.path.clone())
                .and_modify(|e| {
                    if f.ts >= e.ts {
                        *e = f.clone();
                    }
                })
                .or_insert(f);
        }
        latest.into_values().filter(|e| !e.removed).collect()
    }

    pub fn backup(&self, path: &Path, pkg: &str) -> Result<PathBuf, String> {
        let ts = now_ts();
        let safe_pkg = pkg.replace('/', "_");
        let backup_dir = self.backups_dir.join(&safe_pkg).join(ts.to_string());
        fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;

        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let backup_path = backup_dir.join(&filename);

        if path.exists() {
            fs::copy(path, &backup_path).map_err(|e| e.to_string())?;
        }
        Ok(backup_path)
    }

    pub fn remove_package(&self, pkg: &str) -> Result<(), String> {
        let files = self.files_of(pkg);
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.files_path)
            .map_err(|e| e.to_string())?;
        for entry in files {
            let removed = serde_json::json!({
                "ts": now_ts(),
                "path": entry.path,
                "pkg": entry.pkg,
                "version": entry.version,
                "repo": entry.repo,
                "tier": entry.tier,
                "hash": entry.hash,
                "is_symlink": entry.is_symlink,
                "symlink_target": entry.symlink_target,
                "size": entry.size,
                "removed": true,
                "backup_path": entry.backup_path,
            });
            writeln!(
                f,
                "{}",
                serde_json::to_string(&removed).map_err(|e| e.to_string())?
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Tombstone one file record, used when a rebuild finds that the file is
    /// gone from disk.
    pub fn remove_file(&self, entry: &FileEntry) -> Result<(), String> {
        let removed = FileEntry {
            ts: now_ts(),
            path: entry.path.clone(),
            pkg: entry.pkg.clone(),
            version: entry.version.clone(),
            repo: entry.repo.clone(),
            tier: entry.tier,
            hash: entry.hash.clone(),
            is_symlink: entry.is_symlink,
            symlink_target: entry.symlink_target.clone(),
            size: entry.size,
            removed: true,
            backup_path: entry.backup_path.clone(),
        };
        let line = serde_json::to_string(&removed).map_err(|e| e.to_string())?;
        append_json_line(&self.files_path, &line)
    }

    pub fn hash_file(path: &Path) -> Result<String, String> {
        use std::io::Read;
        let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = file.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(format!("sha256:{}", hex_encode(&hasher.finalize())))
    }

    fn essential_path(&self) -> PathBuf {
        PathBuf::from("/citadel/registry/essential.toml")
    }

    pub fn ensure_essential(&self) -> Result<(), String> {
        let path = self.essential_path();
        if path.exists() {
            return Ok(());
        }

        let default = r#"# Essential packages - cannot be removed without --force.
# [packages]: names that must be present
# [alternatives]: groups where ANY one is enough

[packages]
glibc = 0
bash = 0
dbus = 0
ca-certificates = 0

[alternatives.init]
packages = ["systemd", "runit", "openrc", "dinit", "sysvinit"]

[alternatives.kernel]
packages = ["linux", "linux-lts", "linux-zen", "linux-hardened"]

[alternatives.package_manager]
packages = ["pacman", "apt", "xbps", "apk", "dnf"]

[alternatives.sudo]
packages = ["sudo", "doas"]

[alternatives.coreutils]
packages = ["coreutils", "busybox"]
system_paths = ["/usr/bin/ls", "/bin/ls", "/usr/bin/cp", "/bin/cp"]

[alternatives.util_linux]
packages = ["util-linux", "busybox"]
system_paths = ["/usr/bin/mount", "/bin/mount", "/usr/bin/lsblk"]
"#;
        fs::write(&path, default).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn load_essential(&self) -> EssentialConfig {
        let path = self.essential_path();
        let content = fs::read_to_string(&path).unwrap_or_default();
        toml::from_str(&content).unwrap_or(EssentialConfig {
            packages: std::collections::BTreeMap::new(),
            alternatives: std::collections::BTreeMap::new(),
        })
    }

    pub fn save_essential(&self, cfg: &EssentialConfig) -> Result<(), String> {
        let path = self.essential_path();
        let content = toml::to_string_pretty(cfg).map_err(|e| e.to_string())?;
        let header = "# Essential packages - cannot be removed without --force.\n\n";
        fs::write(&path, format!("{}{}", header, content)).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn is_essential(&self, pkg: &str) -> Option<u8> {
        let cfg = self.load_essential();
        cfg.packages.get(pkg).copied()
    }

    pub fn list_essential(&self) -> Vec<(String, u8)> {
        let cfg = self.load_essential();
        cfg.packages.into_iter().collect()
    }

    pub fn add_essential(&self, pkg: &str, tier: u8) -> Result<(), String> {
        let mut cfg = self.load_essential();
        cfg.packages.insert(pkg.to_string(), tier);
        self.save_essential(&cfg)
    }

    pub fn remove_essential(&self, pkg: &str) -> Result<(), String> {
        let mut cfg = self.load_essential();
        cfg.packages.remove(pkg);
        self.save_essential(&cfg)
    }
}

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.total_len += data.len() as u64;
        let mut offset = 0;
        while offset < data.len() {
            let take = (64 - self.buf_len).min(data.len() - offset);
            self.buf[self.buf_len..self.buf_len + take]
                .copy_from_slice(&data[offset..offset + take]);
            self.buf_len += take;
            offset += take;
            if self.buf_len == 64 {
                self.process_block();
                self.buf_len = 0;
            }
        }
    }

    fn process_block(&mut self) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];

        let mut w = [0u32; 64];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            *slot = u32::from_be_bytes([
                self.buf[i * 4],
                self.buf[i * 4 + 1],
                self.buf[i * 4 + 2],
                self.buf[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len * 8;
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, v) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// Collapse `packages.db` into the newest record per name.
///
/// Records whose newest state is a `removed` tombstone are dropped, so the
/// result is exactly the set of currently installed packages.
pub fn latest_packages(
    packages: Vec<PackageEntry>,
) -> std::collections::HashMap<String, PackageEntry> {
    let mut latest: std::collections::HashMap<String, PackageEntry> =
        std::collections::HashMap::new();
    for p in packages {
        latest
            .entry(p.name.clone())
            .and_modify(|e| {
                if p.installed_at >= e.installed_at {
                    *e = p.clone();
                }
            })
            .or_insert(p);
    }
    latest.retain(|_, p| p.reason != "removed");
    latest
}

pub fn record_dir(
    reg: &Registry,
    dir: &Path,
    pkg: &str,
    version: &str,
    repo: &str,
    tier: u8,
) -> Result<usize, String> {
    let mut count = 0;
    fn walk(
        reg: &Registry,
        dir: &Path,
        pkg: &str,
        version: &str,
        repo: &str,
        tier: u8,
        count: &mut usize,
    ) -> Result<(), String> {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(_) => continue,
                };

                if meta.is_dir() {
                    walk(reg, &path, pkg, version, repo, tier, count)?;
                } else {
                    let is_symlink = meta.file_type().is_symlink();
                    let symlink_target = if is_symlink {
                        fs::read_link(&path)
                            .ok()
                            .map(|p| p.to_string_lossy().to_string())
                    } else {
                        None
                    };

                    let hash = if is_symlink {
                        String::new()
                    } else {
                        Registry::hash_file(&path).unwrap_or_default()
                    };

                    let entry = FileEntry {
                        ts: 0,
                        path: path.to_string_lossy().to_string(),
                        pkg: pkg.to_string(),
                        version: version.to_string(),
                        repo: repo.to_string(),
                        tier,
                        hash,
                        is_symlink,
                        symlink_target,
                        size: meta.len(),
                        removed: false,
                        backup_path: None,
                    };
                    reg.record_file(entry)?;
                    *count += 1;
                }
            }
        }
        Ok(())
    }

    walk(reg, dir, pkg, version, repo, tier, &mut count)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, version: &str, installed_at: u64, reason: &str) -> PackageEntry {
        PackageEntry {
            name: name.to_string(),
            version: version.to_string(),
            repo: "test".to_string(),
            tier: 4,
            path: format!("/tmp/{}", name),
            installed_at,
            reason: reason.to_string(),
            alt: false,
        }
    }

    #[test]
    fn latest_packages_prefers_newest_and_drops_tombstones() {
        let packages = vec![
            entry("app", "1.0", 10, "explicit"),
            entry("app", "2.0", 20, "explicit"),
            entry("gone", "1.0", 10, "explicit"),
            entry("gone", "1.0", 20, "removed"),
            entry("dep", "1.0", 10, "auto"),
        ];
        let latest = latest_packages(packages);
        assert_eq!(latest.len(), 2);
        assert_eq!(latest["app"].version, "2.0");
        assert_eq!(latest["dep"].reason, "auto");
        assert!(!latest.contains_key("gone"));
    }
}
