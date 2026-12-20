//! Host-filesystem installs (the default and only install mode).
//!
//! Packages are extracted into a staging tree and merged into the live root
//! filesystem (`/`), so `usr/bin/foo` becomes `/usr/bin/foo`. `/citadel` keeps
//! only metadata: the registry, cache, per-package hook/dependency metadata
//! under `/citadel/alt`, and backups of overwritten host files under
//! `/citadel/backups/alt`.
//!
//! Safety rules:
//!
//! * every destination is resolved with [`crate::citadel::safe_join`];
//! * a file owned by another package aborts the transaction before anything
//!   is written;
//! * files that already exist (owned by the same package or unowned) are
//!   backed up first and restored if the merge fails;
//! * removal only deletes paths recorded in the registry — it never calls
//!   `remove_dir_all` on `/`.

use crate::registry::{FileEntry, Registry};
use colored::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static BACKUP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Root the package files are merged into.
pub fn host_root() -> PathBuf {
    PathBuf::from("/")
}

/// Persistent metadata directory (hooks, dependency metadata) for a host
/// install. Kept outside the live tree so removal can still run hooks.
pub fn meta_dir(pkg: &str) -> PathBuf {
    crate::citadel::root().join("alt").join(sanitize(pkg))
}

/// Legacy metadata directory used by the old user-scoped (`~/.local`) alt
/// installs. Kept only so those entries remain removable.
pub fn legacy_meta_dir(pkg: &str) -> PathBuf {
    crate::citadel::home()
        .join(".local/share/cit/alt")
        .join(sanitize(pkg))
}

/// Metadata directory for a registry entry. Host installs use `/citadel/alt`;
/// legacy user-scoped entries used `~/.local/share/cit/alt`.
pub fn meta_dir_for(pkg: &str, installed_path: &str) -> PathBuf {
    if installed_path == "/" {
        meta_dir(pkg)
    } else {
        legacy_meta_dir(pkg)
    }
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            c => c,
        })
        .collect()
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn backup_base() -> PathBuf {
    crate::citadel::root().join("backups/alt")
}

/// Backup directories CIT has used for host installs. New installs always use
/// `/citadel/backups/alt`; the home directory path is accepted only so legacy
/// user-scoped alt entries can still be removed safely.
fn known_backup_bases() -> Vec<PathBuf> {
    let mut bases = vec![backup_base()];
    let legacy = crate::citadel::home().join(".local/share/cit/backups");
    if legacy != bases[0] {
        bases.push(legacy);
    }
    bases
}

fn backup_root(base: &Path, pkg: &str) -> PathBuf {
    let n = BACKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
    base.join(sanitize(pkg))
        .join(format!("{}-{}", now_nanos(), n))
}

/// Names that describe a package rather than belonging to the live system.
fn is_metadata(rel: &Path) -> bool {
    let text = rel.to_string_lossy();
    let top = text.split('/').next().unwrap_or("");
    matches!(
        top,
        ".PKGINFO"
            | ".INSTALL"
            | ".BUILDINFO"
            | ".MTREE"
            | ".cit-installed"
            | ".cit"
            | "DEBIAN"
            | "hooks"
    ) || top.starts_with(".SIGN.RSA")
        || top.starts_with(".pre-")
        || top.starts_with(".post-")
}

fn collect_sources(
    base: &Path,
    dir: &Path,
    root: &Path,
    out: &mut Vec<(PathBuf, PathBuf, PathBuf)>,
) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed to read {}: {}", dir.display(), e))?;

    for entry in entries.flatten() {
        let src = entry.path();
        let rel = src
            .strip_prefix(base)
            .map_err(|e| e.to_string())?
            .to_path_buf();
        if is_metadata(&rel) {
            continue;
        }

        let file_type = entry
            .file_type()
            .map_err(|e| format!("failed to stat {}: {}", src.display(), e))?;

        if file_type.is_dir() {
            collect_sources(base, &src, root, out)?;
            continue;
        }

        if rel.as_os_str().is_empty() {
            continue;
        }

        let dest = crate::citadel::safe_join(root, &rel)?;
        out.push((src, dest, rel));
    }

    Ok(())
}

/// Reject conflicts before a single byte is written.
fn preflight(
    sources: &[(PathBuf, PathBuf, PathBuf)],
    root: &Path,
    pkg: &str,
) -> Result<(), String> {
    let reg = Registry::open();
    // Collapse the registry once instead of re-reading the append-only log for
    // every destination (packages routinely contain thousands of files).
    let owned: std::collections::HashMap<String, FileEntry> = reg
        .current_files()
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect();
    preflight_owned(sources, root, pkg, &owned)
}

fn preflight_owned(
    sources: &[(PathBuf, PathBuf, PathBuf)],
    root: &Path,
    pkg: &str,
    owned: &std::collections::HashMap<String, FileEntry>,
) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();

    for (_, dest, _) in sources {
        if !seen.insert(dest.clone()) {
            return Err(format!("duplicate destination {}", dest.display()));
        }

        // Use symlink_metadata: a symlink to a directory (for example
        // /var/run -> ../run) is a file entry that can be backed up and
        // replaced, not a real directory conflict.
        let existing_dir = dest
            .symlink_metadata()
            .map(|meta| meta.file_type().is_dir())
            .unwrap_or(false);
        if existing_dir {
            return Err(format!(
                "file conflict: {} is an existing directory",
                dest.display()
            ));
        }

        if let Some(existing) = owned.get(&dest.to_string_lossy().to_string()) {
            if existing.pkg != pkg {
                return Err(format!(
                    "file conflict: {} is owned by package '{}'",
                    dest.display(),
                    existing.pkg
                ));
            }
        }

        // A file standing where we need a directory would make later copies
        // walk outside the intended tree.
        let mut parent = dest.parent();
        while let Some(dir) = parent {
            if dir == root {
                break;
            }
            if dir.exists() && !dir.is_dir() {
                return Err(format!(
                    "file conflict: {} is not a directory",
                    dir.display()
                ));
            }
            parent = dir.parent();
        }
    }

    Ok(())
}

fn backup_one(src: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create backup dir {}: {}", parent.display(), e))?;
    }

    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("failed to stat {}: {}", src.display(), e))?;

    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)
            .map_err(|e| format!("failed to read symlink {}: {}", src.display(), e))?;
        let _ = fs::remove_file(dest);
        symlink(&target, dest)
            .map_err(|e| format!("failed to back up symlink {}: {}", src.display(), e))?;
    } else {
        fs::copy(src, dest).map_err(|e| format!("failed to back up {}: {}", src.display(), e))?;
        let _ = fs::set_permissions(dest, meta.permissions());
    }

    Ok(())
}

fn restore_one(backup: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::remove_file(dest);

    let meta = fs::symlink_metadata(backup)
        .map_err(|e| format!("failed to stat backup {}: {}", backup.display(), e))?;

    if meta.file_type().is_symlink() {
        let target = fs::read_link(backup)
            .map_err(|e| format!("failed to read backup symlink {}: {}", backup.display(), e))?;
        symlink(&target, dest)
            .map_err(|e| format!("failed to restore symlink {}: {}", dest.display(), e))?;
    } else {
        fs::copy(backup, dest)
            .map_err(|e| format!("failed to restore {}: {}", dest.display(), e))?;
        let _ = fs::set_permissions(dest, meta.permissions());
    }

    Ok(())
}

/// Merge the extracted package tree in `staging` into `root`.
///
/// Returns the number of files written and records every destination in the
/// registry so that an alt removal can delete exactly those files later.
pub fn merge(
    staging: &Path,
    root: &Path,
    pkg: &str,
    version: &str,
    repo: &str,
    previous: &[FileEntry],
) -> Result<usize, String> {
    let entries = merge_files(staging, root, pkg, version, repo, previous)?;
    let count = entries.len();

    let reg = Registry::open();
    for entry in entries {
        reg.record_file(entry)?;
    }

    Ok(count)
}

/// Filesystem half of [`merge`], without touching the registry. Kept separate
/// so tests and callers that need rollback control can inspect the entries
/// before recording them.
pub(crate) fn merge_files(
    staging: &Path,
    root: &Path,
    pkg: &str,
    version: &str,
    repo: &str,
    previous: &[FileEntry],
) -> Result<Vec<FileEntry>, String> {
    let backup_dir = backup_root(&backup_base(), pkg);
    merge_files_into(staging, root, pkg, version, repo, previous, backup_dir)
}

/// [`merge_files`] with an explicit backup directory (used by tests so they
/// never need write access to `/citadel`).
#[allow(clippy::too_many_arguments)]
fn merge_files_into(
    staging: &Path,
    root: &Path,
    pkg: &str,
    version: &str,
    repo: &str,
    previous: &[FileEntry],
    backup_dir: PathBuf,
) -> Result<Vec<FileEntry>, String> {
    let mut sources = Vec::new();
    collect_sources(staging, staging, root, &mut sources)?;

    if sources.is_empty() {
        return Err(format!("package '{}' contains no installable files", pkg));
    }

    preflight(&sources, root, pkg)?;

    let mut written: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut created_backups: Vec<PathBuf> = Vec::new();
    let mut entries: Vec<FileEntry> = Vec::new();

    // Backups recorded by an earlier version of this package win: they hold
    // the original host file that was overwritten on the first alt install.
    let existing_backups: std::collections::HashMap<String, PathBuf> = previous
        .iter()
        .filter_map(|entry| {
            entry
                .backup_path
                .as_ref()
                .map(|backup| (entry.path.clone(), PathBuf::from(backup)))
        })
        .filter(|(_, backup)| backup.symlink_metadata().is_ok())
        .collect();

    let result = (|| -> Result<(), String> {
        for (src, dest, rel_dest) in &sources {
            let meta = fs::symlink_metadata(src)
                .map_err(|e| format!("failed to stat {}: {}", src.display(), e))?;

            // Create missing parent directories, remembering the new ones so a
            // failed merge can remove them again.
            let parent = dest
                .parent()
                .ok_or_else(|| format!("invalid destination {}", dest.display()))?;
            let mut missing = Vec::new();
            let mut probe = parent.to_path_buf();
            while !probe.exists() {
                missing.push(probe.clone());
                match probe.parent() {
                    Some(p) => probe = p.to_path_buf(),
                    None => break,
                }
            }
            for dir in missing.iter().rev() {
                fs::create_dir(dir)
                    .map_err(|e| format!("failed to create {}: {}", dir.display(), e))?;
                created_dirs.push(dir.clone());
            }

            // Never follow a parent symlink out of the install root.
            let canon_parent = fs::canonicalize(parent)
                .map_err(|e| format!("failed to resolve {}: {}", parent.display(), e))?;
            let canon_allowed = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            if !canon_parent.starts_with(&canon_allowed) {
                return Err(format!(
                    "refusing to write outside {}: {}",
                    canon_allowed.display(),
                    dest.display()
                ));
            }

            let dest_key = dest.to_string_lossy().to_string();
            let backup = if let Some(existing) = existing_backups.get(&dest_key) {
                Some(existing.clone())
            } else if dest.symlink_metadata().is_ok() {
                let path = backup_dir.join(rel_dest);
                backup_one(dest, &path)?;
                created_backups.push(path.clone());
                Some(path)
            } else {
                None
            };

            // Register for rollback *before* touching the destination so a
            // partially written file is cleaned up too.
            written.push((dest.clone(), backup.clone()));

            if meta.file_type().is_symlink() {
                let target = fs::read_link(src)
                    .map_err(|e| format!("failed to read symlink {}: {}", src.display(), e))?;
                let _ = fs::remove_file(dest);
                symlink(&target, dest)
                    .map_err(|e| format!("failed to create symlink {}: {}", dest.display(), e))?;
            } else {
                let _ = fs::remove_file(dest);
                fs::copy(src, dest)
                    .map_err(|e| format!("failed to copy to {}: {}", dest.display(), e))?;
                let mut perms = meta.permissions();
                if perms.mode() & 0o777 == 0 {
                    perms.set_mode(0o644);
                }
                fs::set_permissions(dest, perms).map_err(|e| {
                    format!("failed to set permissions on {}: {}", dest.display(), e)
                })?;
            }

            let is_symlink = meta.file_type().is_symlink();
            let symlink_target = if is_symlink {
                fs::read_link(dest)
                    .ok()
                    .map(|p| p.to_string_lossy().to_string())
            } else {
                None
            };
            let hash = if is_symlink {
                String::new()
            } else {
                Registry::hash_file(dest).unwrap_or_default()
            };

            entries.push(FileEntry {
                ts: 0,
                path: dest.to_string_lossy().to_string(),
                pkg: pkg.to_string(),
                version: version.to_string(),
                repo: repo.to_string(),
                tier: 0,
                hash,
                is_symlink,
                symlink_target,
                size: meta.len(),
                removed: false,
                backup_path: backup
                    .as_ref()
                    .map(|path| path.to_string_lossy().to_string()),
            });
        }

        Ok(())
    })();

    if let Err(e) = result {
        for (dest, backup) in written.iter().rev() {
            match backup {
                Some(b) if created_backups.iter().any(|created| created == b) => {
                    let _ = restore_one(b, dest);
                }
                Some(_) => {
                    // Reused backup from a previous install: the caller
                    // restores the old package files from its own snapshot.
                }
                None => {
                    let _ = fs::remove_file(dest);
                }
            }
        }
        for backup in &created_backups {
            let _ = fs::remove_file(backup);
        }
        for dir in created_dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(e);
    }

    Ok(entries)
}

/// Delete the files recorded for a host package.
///
/// `prune` removes empty parent directories (only for legacy user-scoped
/// roots; never for the live `/` tree). `restore_backups` puts back files the
/// package had overwritten, instead of simply deleting them.
pub fn remove_recorded(
    files: &[FileEntry],
    root: &Path,
    prune: bool,
    restore_backups: bool,
) -> usize {
    let bases = known_backup_bases();
    remove_recorded_at(files, root, prune, restore_backups, &bases)
}

fn remove_recorded_at(
    files: &[FileEntry],
    root: &Path,
    prune: bool,
    restore_backups: bool,
    backup_bases: &[PathBuf],
) -> usize {
    let mut removed = 0usize;
    let mut dirs = std::collections::BTreeSet::new();
    let mut used_backups: Vec<(PathBuf, PathBuf)> = Vec::new();

    for entry in files {
        let path = Path::new(&entry.path);
        if path == root || !crate::citadel::path_within(root, path) {
            continue;
        }

        if restore_backups {
            if let Some(backup) = &entry.backup_path {
                let backup = Path::new(backup);
                // Never trust a path from the registry blindly: only restore
                // files that CIT itself saved under one of its backup bases.
                let base = backup_bases
                    .iter()
                    .find(|base| crate::citadel::path_within(base, backup));
                if let Some(base) = base {
                    if backup.symlink_metadata().is_ok() {
                        match restore_one(backup, path) {
                            Ok(()) => {
                                removed += 1;
                                used_backups.push((backup.to_path_buf(), base.clone()));
                                continue;
                            }
                            Err(e) => {
                                eprintln!(
                                    "  {} could not restore {}: {}",
                                    "\u{26a0}".yellow().bold(),
                                    path.display(),
                                    e
                                );
                            }
                        }
                    }
                }
            }
        }

        if path.symlink_metadata().is_ok() && fs::remove_file(path).is_ok() {
            removed += 1;
        }
        if let Some(parent) = path.parent() {
            dirs.insert(parent.to_path_buf());
        }
    }

    // Prune empty backup directories, but never remove the shared base.
    for (backup, base) in used_backups {
        let _ = fs::remove_file(&backup);
        let mut dir = backup.parent().map(Path::to_path_buf);
        while let Some(current) = dir {
            if current == base || !current.starts_with(&base) {
                break;
            }
            if fs::remove_dir(&current).is_err() {
                break;
            }
            dir = current.parent().map(Path::to_path_buf);
        }
    }

    if prune {
        let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
        dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for start in dirs {
            let mut dir = start;
            while dir != root && dir.starts_with(root) {
                if fs::remove_dir(&dir).is_err() {
                    break;
                }
                match dir.parent() {
                    Some(p) => dir = p.to_path_buf(),
                    None => break,
                }
            }
        }
    }

    removed
}

/// Copy an alt package's current files aside so an upgrade can be rolled back.
pub fn backup_files(files: &[FileEntry], pkg: &str, root: &Path) -> Result<PathBuf, String> {
    let dir = backup_root(&backup_base(), pkg);
    let result = (|| -> Result<(), String> {
        for entry in files {
            let path = Path::new(&entry.path);
            if path == root || !crate::citadel::path_within(root, path) {
                continue;
            }
            if path.symlink_metadata().is_err() {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(path);
            backup_one(path, &dir.join(rel))?;
        }
        Ok(())
    })();

    if let Err(e) = result {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(dir)
}

/// Restore files saved by [`backup_files`] after a failed upgrade.
pub fn restore_files(backup_dir: &Path, files: &[FileEntry], root: &Path) -> Result<(), String> {
    for entry in files {
        let path = Path::new(&entry.path);
        if path == root || !crate::citadel::path_within(root, path) {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(path);
        let backup = backup_dir.join(rel);
        if backup.symlink_metadata().is_ok() {
            restore_one(&backup, path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cit-alt-{}-{}-{}",
            tag,
            std::process::id(),
            now_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn host_root_is_the_live_filesystem() {
        assert_eq!(host_root(), PathBuf::from("/"));
    }

    #[test]
    fn metadata_members_are_ignored() {
        assert!(is_metadata(Path::new(".PKGINFO")));
        assert!(is_metadata(Path::new("DEBIAN/control")));
        assert!(is_metadata(Path::new("hooks/post-install.sh")));
        assert!(!is_metadata(Path::new("usr/bin/demo")));
    }

    #[test]
    fn preflight_rejects_conflicting_ownership() {
        let base = temp_dir("conflict");
        let root = base.join("root");
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        let src = base.join("tool");
        fs::write(&src, b"new").unwrap();
        let dest = root.join("usr/bin/tool");
        let sources = vec![(src, dest.clone(), PathBuf::from("usr/bin/tool"))];

        let mut owned = std::collections::HashMap::new();
        owned.insert(
            dest.to_string_lossy().to_string(),
            FileEntry {
                ts: 0,
                path: dest.to_string_lossy().to_string(),
                pkg: "other".to_string(),
                version: "1.0".to_string(),
                repo: "test/repo".to_string(),
                tier: 0,
                hash: String::new(),
                is_symlink: false,
                symlink_target: None,
                size: 3,
                removed: false,
                backup_path: None,
            },
        );

        let err = preflight_owned(&sources, &root, "mine", &owned).unwrap_err();
        assert!(err.contains("owned by package 'other'"), "{}", err);

        // The same package may replace its own files on upgrade.
        if let Some(entry) = owned.get_mut(&dest.to_string_lossy().to_string()) {
            entry.pkg = "mine".to_string();
        }
        assert!(preflight_owned(&sources, &root, "mine", &owned).is_ok());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn preflight_allows_replacing_a_symlink_to_a_directory() {
        let base = temp_dir("symlink-dir");
        let root = base.join("root");
        fs::create_dir_all(root.join("run")).unwrap();
        fs::create_dir_all(root.join("var")).unwrap();
        symlink("../run", root.join("var/run")).unwrap();
        let src = base.join("run-link");
        symlink("../run", &src).unwrap();
        let dest = root.join("var/run");
        let sources = vec![(src, dest.clone(), PathBuf::from("var/run"))];

        assert!(preflight_owned(
            &sources,
            &root,
            "filesystem",
            &std::collections::HashMap::new()
        )
        .is_ok());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn merge_restores_overwritten_host_files() {
        let base = temp_dir("restore");
        let staging = base.join("staging");
        let root = base.join("root");
        fs::create_dir_all(staging.join("usr/bin")).unwrap();
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        fs::write(staging.join("usr/bin/tool"), b"package v1\n").unwrap();
        fs::write(root.join("usr/bin/tool"), b"host original\n").unwrap();

        let backups = base.join("backups");
        let first = merge_files_into(
            &staging,
            &root,
            "tool",
            "1.0",
            "test/repo",
            &[],
            backups.clone(),
        )
        .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(
            fs::read(root.join("usr/bin/tool")).unwrap(),
            b"package v1\n"
        );
        let backup = first[0]
            .backup_path
            .clone()
            .expect("host file was backed up");
        assert!(Path::new(&backup).exists());

        // Simulate an upgrade: the old package file is removed, then v2 is
        // merged while carrying the original host backup forward.
        remove_recorded_at(&first, &root, true, false, &[base.join("backups")]);
        assert!(!root.join("usr/bin/tool").exists());
        fs::write(staging.join("usr/bin/tool"), b"package v2\n").unwrap();
        let second =
            merge_files_into(&staging, &root, "tool", "2.0", "test/repo", &first, backups).unwrap();
        assert_eq!(second[0].backup_path.as_deref(), Some(backup.as_str()));
        assert_eq!(
            fs::read(root.join("usr/bin/tool")).unwrap(),
            b"package v2\n"
        );

        // Removing v2 restores the file that was there before CIT touched it.
        remove_recorded_at(&second, &root, true, true, &[base.join("backups")]);
        assert_eq!(
            fs::read(root.join("usr/bin/tool")).unwrap(),
            b"host original\n"
        );
        assert!(!Path::new(&backup).exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn merge_and_remove_only_touch_recorded_files() {
        let base = temp_dir("merge");
        let staging = base.join("staging");
        let root = base.join("root");
        fs::create_dir_all(staging.join("usr/bin")).unwrap();
        fs::create_dir_all(staging.join("usr/share/demo")).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(staging.join("usr/bin/demo"), b"#!/bin/sh\necho hi\n").unwrap();
        fs::write(staging.join("usr/share/demo/data"), b"data").unwrap();
        fs::write(staging.join(".PKGINFO"), b"pkgname = demo\n").unwrap();
        fs::write(root.join("keep"), b"keep").unwrap();

        let entries = merge_files_into(
            &staging,
            &root,
            "demo",
            "1.0",
            "test/repo",
            &[],
            base.join("backups"),
        )
        .unwrap();
        assert_eq!(entries.len(), 2);
        assert!(root.join("usr/bin/demo").exists());
        assert!(!root.join(".PKGINFO").exists());
        assert!(root.join("keep").exists());

        let ours: Vec<_> = entries
            .iter()
            .filter(|f| f.path.starts_with(root.to_str().unwrap()))
            .cloned()
            .collect();
        assert_eq!(ours.len(), 2);
        remove_recorded_at(&ours, &root, true, false, &[base.join("backups")]);
        assert!(!root.join("usr/bin/demo").exists());
        assert!(root.join("keep").exists());

        let _ = fs::remove_dir_all(&base);
    }
}
