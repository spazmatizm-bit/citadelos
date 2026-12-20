//! Source repositories and source-build helpers.
//!
//! `sinstall` can build a local recipe or resolve one by name from a source
//! repository.  Two repository types are supported:
//!
//! * `aur`    — Arch User Repository (PKGBUILD via git);
//! * `gentoo` — the Gentoo ebuild tree (network single-package fetch or a
//!   local Portage tree).
//!
//! This module holds the shared atom parsing and installed-package queries.

pub mod aur;
pub mod gentoo;
pub mod vercmp;

use std::collections::BTreeMap;

/// Reduce an Arch/AUR dependency atom to a package name.
///
/// `libfoo>=1.2`, `libfoo:1.0`, `foo.so=1-64` and `so:libfoo.so=1-64` are all
/// reduced or rejected the same way `makepkg` treats them.
pub fn clean_aur_atom(raw: &str) -> Option<String> {
    let mut dep = raw.trim();
    if dep.is_empty() || dep.starts_with('-') {
        return None;
    }

    // Soname / command / pkgconfig providers are not packages.
    if dep.starts_with("so:")
        || dep.starts_with("cmd:")
        || dep.starts_with("pc:")
        || dep.starts_with("path:")
        || dep.starts_with("lib:")
    {
        return None;
    }

    dep = dep.trim_start_matches(['!', '~']);
    dep = dep.trim_start_matches(['<', '>', '=']);

    // Strip a soname/version suffix (`foo:1.0`, `foo.so=1-64`).
    if let Some(idx) = dep.find([':', '=']) {
        dep = &dep[..idx];
    }
    if let Some(idx) = dep.find(['<', '>']) {
        dep = &dep[..idx];
    }

    let dep = dep.trim();
    if dep.is_empty() || dep.contains('/') || dep.contains(' ') {
        None
    } else {
        Some(dep.to_string())
    }
}

/// Reduce a Gentoo dependency atom to a bare package name.
///
/// `dev-libs/foo`, `>=dev-libs/foo-1.2`, `dev-libs/foo:0`, and
/// `dev-libs/foo[ssl]` all become `foo`.  Virtuals are skipped: they describe
/// host capabilities, not a package CIT should try to build.
pub fn clean_gentoo_atom(raw: &str) -> Option<String> {
    clean_gentoo_atom_full(raw)
        .map(|atom| atom.rsplit('/').next().unwrap_or(atom.as_str()).to_string())
}

/// Like [`clean_gentoo_atom`], but keeps the category (`dev-libs/foo`).
///
/// Keeping the category lets dependency resolution pick the exact package
/// even when two categories publish the same name.
pub fn clean_gentoo_atom_full(raw: &str) -> Option<String> {
    let mut dep = raw.trim();
    if dep.is_empty()
        || dep == "||"
        || dep == "("
        || dep == ")"
        || dep.starts_with('-')
        || dep.starts_with("!")
    {
        return None;
    }

    dep = dep.trim_start_matches(['~', '<', '>', '=']);
    if let Some(idx) = dep.find('[') {
        dep = &dep[..idx];
    }
    if let Some(idx) = dep.find(':') {
        dep = &dep[..idx];
    }

    let (category, name) = match dep.split_once('/') {
        Some((category, name)) => (category, name),
        None => ("", dep),
    };
    if category == "virtual" || category == "acct-user" || category == "acct-group" {
        return None;
    }

    // Strip the version: the last '-' followed by a digit.
    let bytes = name.as_bytes();
    let mut end = name.len();
    for i in (1..bytes.len()).rev() {
        if bytes[i] == b'-' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
            end = i;
            break;
        }
    }
    let name = &name[..end];
    if name.is_empty() {
        return None;
    }
    if category.is_empty() {
        Some(name.to_string())
    } else {
        Some(format!("{}/{}", category, name))
    }
}

/// Every package name the host and CIT know about, with its version.
pub fn installed_versions() -> BTreeMap<String, String> {
    let ctx = crate::compat::Ctx::from_env();
    crate::compat::package_db(&ctx)
        .into_iter()
        .filter(|(_, pkg)| pkg.installed())
        .map(|(name, pkg)| (name, pkg.version))
        .collect()
}

pub fn is_installed(name: &str) -> bool {
    installed_versions().contains_key(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_arch_atoms() {
        assert_eq!(clean_aur_atom("glibc").as_deref(), Some("glibc"));
        assert_eq!(clean_aur_atom("libfoo>=1.2").as_deref(), Some("libfoo"));
        assert_eq!(clean_aur_atom("libfoo:1.0").as_deref(), Some("libfoo"));
        assert_eq!(clean_aur_atom("so:libfoo.so=1-64"), None);
        assert_eq!(clean_aur_atom("cmd:foo"), None);
        assert_eq!(clean_aur_atom(""), None);
    }

    #[test]
    fn cleans_gentoo_atoms() {
        assert_eq!(clean_gentoo_atom("dev-libs/foo").as_deref(), Some("foo"));
        assert_eq!(
            clean_gentoo_atom(">=dev-libs/foo-1.2.3").as_deref(),
            Some("foo")
        );
        assert_eq!(
            clean_gentoo_atom("dev-libs/foo:0[ssl]").as_deref(),
            Some("foo")
        );
        assert_eq!(clean_gentoo_atom("virtual/libc"), None);
        assert_eq!(clean_gentoo_atom("!dev-libs/foo"), None);
        assert_eq!(
            clean_gentoo_atom_full(">=dev-libs/foo-1.2.3").as_deref(),
            Some("dev-libs/foo")
        );
        assert_eq!(clean_gentoo_atom_full("foo").as_deref(), Some("foo"));
    }
}
