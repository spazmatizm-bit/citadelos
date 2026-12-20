//! Declarative `libalpm` hooks, the mechanism current Arch packages use in
//! place of `.INSTALL` scripts.
//!
//! A hook file declares one or more triggers and one action:
//!
//! ```ini
//! [Trigger]
//! Operation = Install
//! Operation = Upgrade
//! Type = Path
//! Target = usr/share/ca-certificates/trust-source/*
//!
//! [Action]
//! Description = Rebuilding certificate stores...
//! When = PostTransaction
//! Exec = /usr/bin/update-ca-trust
//! ```
//!
//! pacman evaluates hooks from every installed package after a transaction.
//! CIT does the same for the package being installed: it gathers hook files
//! from the package archive and from the packages already in the tree (or the
//! live root for `--alt`), then runs the actions whose triggers match the
//! package name or one of its files.
//!
//! Tier installs must never mutate the host. An `Exec` whose program is
//! answered by the compatibility shims is safe to run (the shims are no-ops or
//! tree-scoped); anything else is reported as a live-root-only hook and
//! skipped unless the install used `--alt`.

use super::{tar_member, Hook};
use crate::compat;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn hooks_for_transaction(
    pkg_name: &str,
    pkg_path: &Path,
    install_dir: &Path,
    alt: bool,
    upgrading: bool,
) -> Vec<Hook> {
    let operation = if upgrading { "upgrade" } else { "install" };
    let phase = if upgrading {
        "post-upgrade"
    } else {
        "post-install"
    };

    let files = package_files(pkg_path);
    let mut hooks = Vec::new();

    for (label, content) in collect_hook_files(pkg_path, install_dir, alt) {
        let Some(action) = matching_action(&content, operation, pkg_name, &files) else {
            continue;
        };
        if action.exec.trim().is_empty() {
            continue;
        }
        // `--alt` only acts on the live root for tiers 1-3. A tier-4 alt
        // install lands in ~/.local, where absolute-path hook helpers still
        // refer to the host and must not be run.
        let (script, live_root_only) = if alt && install_dir != Path::new("/") {
            (format!("#!/bin/sh\n{}\n", action.exec.trim()), true)
        } else {
            prepare_exec(&action.exec, alt)
        };
        let origin = match action.description.trim() {
            "" => format!("arch hook {}", label),
            description => format!("arch hook {} ({})", label, description),
        };
        let mut hook = Hook::shell(phase, script, &origin);
        hook.live_root_only = live_root_only;
        hooks.push(hook);
    }

    hooks
}

#[derive(Default)]
struct Trigger {
    operations: Vec<String>,
    kind: String,
    targets: Vec<String>,
}

#[derive(Default)]
struct Action {
    when: String,
    exec: String,
    description: String,
}

#[derive(Default)]
struct ParsedHook {
    triggers: Vec<Trigger>,
    action: Action,
}

fn parse_hook(content: &str) -> ParsedHook {
    let mut parsed = ParsedHook::default();
    let mut section = "";

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            section = if line.eq_ignore_ascii_case("[trigger]") {
                parsed.triggers.push(Trigger::default());
                "trigger"
            } else if line.eq_ignore_ascii_case("[action]") {
                "action"
            } else {
                ""
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();

        match section {
            "trigger" => {
                let Some(trigger) = parsed.triggers.last_mut() else {
                    continue;
                };
                match key.as_str() {
                    "operation" => trigger.operations.push(value.to_ascii_lowercase()),
                    "type" => trigger.kind = value.to_ascii_lowercase(),
                    "target" => trigger
                        .targets
                        .push(value.trim_start_matches('/').to_string()),
                    _ => {}
                }
            }
            "action" => match key.as_str() {
                "when" => parsed.action.when = value.to_ascii_lowercase(),
                "exec" => parsed.action.exec = value.to_string(),
                "description" => parsed.action.description = value.to_string(),
                _ => {}
            },
            _ => {}
        }
    }

    parsed
}

fn matching_action(
    content: &str,
    operation: &str,
    pkg_name: &str,
    files: &[String],
) -> Option<Action> {
    let parsed = parse_hook(content);

    // An omitted `When` defaults to post-transaction, matching libalpm.
    if !parsed.action.when.is_empty() && parsed.action.when != "posttransaction" {
        return None;
    }
    if parsed.action.exec.trim().is_empty() {
        return None;
    }

    for trigger in &parsed.triggers {
        if !trigger.operations.is_empty() && !trigger.operations.iter().any(|op| op == operation) {
            continue;
        }
        match trigger.kind.as_str() {
            "package" => {
                if trigger
                    .targets
                    .iter()
                    .any(|target| glob_match(target, pkg_name))
                {
                    return Some(parsed.action);
                }
            }
            "path" => {
                for target in &trigger.targets {
                    if files.iter().any(|file| file_matches(target, file)) {
                        return Some(parsed.action);
                    }
                }
            }
            _ => {}
        }
    }

    None
}

/// Gather hook files from the package archive and from the surrounding
/// installation root, deduplicating identical hook bodies.
fn collect_hook_files(pkg_path: &Path, install_dir: &Path, alt: bool) -> Vec<(String, String)> {
    let mut found: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut add =
        |label: String, content: String, found: &mut BTreeMap<String, Vec<(String, String)>>| {
            let name = Path::new(&label)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| label.clone());
            if !seen.insert(content.clone()) {
                return;
            }
            found.entry(name).or_default().push((label, content));
        };

    for member in package_members(pkg_path) {
        if member.starts_with("usr/share/libalpm/hooks/") && member.ends_with(".hook") {
            if let Some(content) = tar_member(pkg_path, &member) {
                add(member, content, &mut found);
            }
        }
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    if alt {
        if install_dir == Path::new("/") {
            dirs.push(PathBuf::from("/usr/share/libalpm/hooks"));
            // Administrator hooks have the same format and ordering.
            dirs.push(PathBuf::from("/etc/pacman.d/hooks"));
        } else {
            // A tier-4 `--alt` install lives in ~/.local; pacman semantics do
            // not apply to the host, so only look inside that prefix.
            dirs.push(install_dir.join("usr/share/libalpm/hooks"));
            dirs.push(install_dir.join("share/libalpm/hooks"));
        }
    } else {
        dirs.push(install_dir.join("usr/share/libalpm/hooks"));
        if let Some(parent) = install_dir.parent() {
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        dirs.push(path.join("usr/share/libalpm/hooks"));
                    }
                }
            }
        }
    }

    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "hook"))
            .collect();
        paths.sort();
        for path in paths {
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            add(path.to_string_lossy().to_string(), content, &mut found);
        }
    }

    found.into_values().flatten().collect()
}

/// Files provided by a package archive, with directory entries included so a
/// trigger such as `usr/share/fonts/*` can match a directory.
fn package_files(pkg_path: &Path) -> Vec<String> {
    package_members(pkg_path)
        .into_iter()
        .filter(|member| !member.starts_with('.'))
        .collect()
}

fn package_members(pkg_path: &Path) -> Vec<String> {
    let Ok(output) = Command::new("tar")
        .arg("--ignore-zeros")
        .arg("-tf")
        .arg(pkg_path)
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| {
            line.trim_start_matches("./")
                .trim_end_matches('/')
                .to_string()
        })
        .filter(|line| !line.is_empty() && line != ".")
        .collect()
}

/// Rewrite an `Exec` line for a tier install when its program is emulated.
///
/// The second field reports whether the hook is only safe on a live root.
fn prepare_exec(exec: &str, alt: bool) -> (String, bool) {
    if alt {
        return (format!("#!/bin/sh\n{}\n", exec.trim()), false);
    }

    let line = exec.trim();
    if line
        .chars()
        .any(|c| matches!(c, ';' | '&' | '|' | '>' | '<' | '`' | '$' | '\n'))
    {
        return (format!("#!/bin/sh\n{}\n", line), true);
    }

    let mut tokens: Vec<String> = line.split_whitespace().map(|t| t.to_string()).collect();
    if tokens.is_empty() {
        return (format!("#!/bin/sh\n{}\n", line), true);
    }

    let mut command_index = 0;
    let mut tool = tool_name(&tokens[0]);
    if tool == "env" {
        tokens[0] = "env".to_string();
        command_index = 1;
        while command_index < tokens.len() && tokens[command_index].contains('=') {
            command_index += 1;
        }
        if command_index >= tokens.len() {
            return (format!("#!/bin/sh\n{}\n", line), true);
        }
        tool = tool_name(&tokens[command_index]);
    }

    if !compat::emulates_tool(&tool) {
        return (format!("#!/bin/sh\n{}\n", line), true);
    }

    tokens[command_index] = tool;
    (format!("#!/bin/sh\n{}\n", tokens.join(" ")), false)
}

/// Match a target against a file and its ancestor directories. Archives store
/// directory entries, but deriving them from the paths keeps matching correct
/// even when a listing omits them.
fn file_matches(pattern: &str, file: &str) -> bool {
    if glob_match(pattern, file) {
        return true;
    }
    let mut end = file.len();
    while let Some(position) = file[..end].rfind('/') {
        if position == 0 {
            break;
        }
        end = position;
        if glob_match(pattern, &file[..end]) {
            return true;
        }
    }
    false
}

fn tool_name(token: &str) -> String {
    Path::new(token)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| token.to_string())
}

/// Shell-style path globbing without crossing `/`, the way libalpm matches
/// hook targets. `*` and `?` never consume a slash; directory entries are part
/// of the file list, so `usr/share/fonts/*` still sees `usr/share/fonts/TTF`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut memo: HashMap<(usize, usize), bool> = HashMap::new();

    fn walk(
        pattern: &[char],
        text: &[char],
        pi: usize,
        ti: usize,
        memo: &mut HashMap<(usize, usize), bool>,
    ) -> bool {
        if let Some(found) = memo.get(&(pi, ti)) {
            return *found;
        }
        let result = if pi == pattern.len() {
            ti == text.len()
        } else {
            match pattern[pi] {
                '*' => {
                    walk(pattern, text, pi + 1, ti, memo)
                        || (ti < text.len()
                            && text[ti] != '/'
                            && walk(pattern, text, pi, ti + 1, memo))
                }
                '?' => {
                    ti < text.len() && text[ti] != '/' && walk(pattern, text, pi + 1, ti + 1, memo)
                }
                c => ti < text.len() && text[ti] == c && walk(pattern, text, pi + 1, ti + 1, memo),
            }
        };
        memo.insert((pi, ti), result);
        result
    }

    walk(&pattern, &text, 0, 0, &mut memo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cit-alpm-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hook_file(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        path
    }

    const CA_HOOK: &str = "\
[Trigger]
Operation = Install
Operation = Upgrade
Type = Path
Target = usr/share/ca-certificates/trust-source/*

[Action]
Description = Rebuilding certificate stores...
When = PostTransaction
Exec = /usr/bin/update-ca-trust
";

    #[test]
    fn path_trigger_matches_package_files() {
        let action = matching_action(
            CA_HOOK,
            "install",
            "ca-certificates-utils",
            &["usr/share/ca-certificates/trust-source/anchors/demo.pem".to_string()],
        )
        .unwrap();
        assert_eq!(action.exec, "/usr/bin/update-ca-trust");
    }

    #[test]
    fn path_trigger_does_not_match_unrelated_files() {
        assert!(
            matching_action(CA_HOOK, "install", "hello", &["usr/bin/hello".to_string()],).is_none()
        );
    }

    #[test]
    fn package_trigger_matches_by_name() {
        let hook = "\
[Trigger]
Operation = Install
Operation = Upgrade
Target = glibc
Type = Package

[Action]
Description = Configuring dynamic linker run-time bindings...
When = PostTransaction
Exec = /usr/bin/ldconfig -r .
";
        let action = matching_action(hook, "install", "glibc", &[]).unwrap();
        assert_eq!(action.exec, "/usr/bin/ldconfig -r .");
        assert!(matching_action(hook, "install", "glibc-locales", &[]).is_none());
    }

    #[test]
    fn pre_transaction_hooks_are_skipped() {
        let hook = "\
[Trigger]
Operation = Remove
Target = glibc
Type = Package

[Action]
When = PreTransaction
Exec = /usr/bin/rm --force /etc/ld.so.cache
";
        assert!(matching_action(hook, "install", "glibc", &[]).is_none());
    }

    #[test]
    fn emulated_execs_run_in_tier_installs() {
        let (script, live_root_only) = prepare_exec("/usr/bin/ldconfig -r .", false);
        assert!(!live_root_only);
        assert!(script.contains("ldconfig -r ."));
        assert!(!script.contains("/usr/bin/ldconfig"));
    }

    #[test]
    fn unknown_execs_are_live_root_only() {
        let (_, live_root_only) = prepare_exec("/usr/bin/update-ca-trust", false);
        assert!(live_root_only);

        let (_, metacharacters) = prepare_exec("/usr/bin/ldconfig && true", false);
        assert!(metacharacters);
    }

    #[test]
    fn env_wrapped_execs_resolve_the_wrapped_tool() {
        let (script, live_root_only) = prepare_exec(
            "/usr/bin/env PKGSYSTEM_ENABLE_FSYNC=0 /usr/bin/update-mime-database /usr/share/mime",
            false,
        );
        assert!(!live_root_only);
        assert!(script.contains("update-mime-database"));
        assert!(!script.contains("/usr/bin/update-mime-database"));
    }

    #[test]
    fn globs_stop_at_slashes() {
        assert!(glob_match("usr/share/fonts/*", "usr/share/fonts/TTF"));
        assert!(!glob_match(
            "usr/share/fonts/*",
            "usr/share/fonts/TTF/demo.ttf"
        ));
        assert!(glob_match(
            "etc/ld.so.conf.d/*",
            "etc/ld.so.conf.d/demo.conf"
        ));
        assert!(glob_match(
            "usr/lib/gconv/gconv-modules",
            "usr/lib/gconv/gconv-modules"
        ));
        assert!(!glob_match(
            "usr/lib/gconv/gconv-modules",
            "usr/lib/gconv/gconv-modules.cache"
        ));
    }

    #[test]
    fn collection_prefers_local_hook_files() {
        let dir = temp_dir("collect");
        let package = temp_dir("package");
        let archive = package.join("demo.pkg.tar");
        assert!(Command::new("tar")
            .args([
                "-cf",
                archive.to_str().unwrap(),
                "-C",
                package.to_str().unwrap(),
                "."
            ])
            .status()
            .unwrap()
            .success());

        let hook_dir = dir.join("usr/share/libalpm/hooks");
        fs::create_dir_all(&hook_dir).unwrap();
        hook_file(&hook_dir, "demo.hook", CA_HOOK);

        let hooks = collect_hook_files(&archive, &dir, false);
        assert!(hooks.iter().any(|(label, _)| label.ends_with("demo.hook")));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&package);
    }
}
