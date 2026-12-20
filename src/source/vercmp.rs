//! Gentoo-style version comparison.
//!
//! Portage versions are richer than Arch/Debian/RPM ones: numeric components,
//! an optional letter suffix (`1.0a`), `_alpha`/`_beta`/`_pre`/`_rc`/`_p`
//! suffixes, and a `-rN` revision.  This is a compact implementation of the
//! ordering rules used to pick the newest ebuild.

use std::cmp::Ordering;

#[derive(Debug, PartialEq, Eq)]
struct Parsed {
    numbers: Vec<(u64, String)>,
    suffixes: Vec<(i32, u64)>,
    revision: u64,
}

fn suffix_rank(name: &str) -> i32 {
    match name {
        "alpha" => 0,
        "beta" => 1,
        "pre" => 2,
        "rc" => 3,
        // No suffix is newer than any pre-release but older than a patch.
        "" => 4,
        "p" => 5,
        _ => 4,
    }
}

fn parse(version: &str) -> Parsed {
    let version = version.trim();

    // Trailing -rN revision.
    let (version, revision) = match version.rfind("-r") {
        Some(idx) => {
            let digits = &version[idx + 2..];
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                (&version[..idx], digits.parse().unwrap_or(0))
            } else {
                (version, 0)
            }
        }
        None => (version, 0),
    };

    // Base + _suffix parts.
    let mut parts = version.split('_');
    let base = parts.next().unwrap_or("");
    let mut suffixes = Vec::new();
    for part in parts {
        let split = part
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(part.len());
        let (name, digits) = part.split_at(split);
        let num = if digits.is_empty() {
            0
        } else {
            digits.parse().unwrap_or(0)
        };
        suffixes.push((suffix_rank(name), num));
    }

    let mut numbers = Vec::new();
    for component in base.split('.') {
        let split = component
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(component.len());
        let (digits, letters) = component.split_at(split);
        let num = if digits.is_empty() {
            0
        } else {
            digits.parse().unwrap_or(0)
        };
        numbers.push((num, letters.to_ascii_lowercase()));
    }

    Parsed {
        numbers,
        suffixes,
        revision,
    }
}

/// Compare two Gentoo versions.  Returns `Ordering::Less` when `a` is older.
pub fn compare(a: &str, b: &str) -> Ordering {
    let a = parse(a);
    let b = parse(b);

    let len = a.numbers.len().max(b.numbers.len());
    for i in 0..len {
        let (an, al) = a.numbers.get(i).cloned().unwrap_or((0, String::new()));
        let (bn, bl) = b.numbers.get(i).cloned().unwrap_or((0, String::new()));
        match an.cmp(&bn) {
            Ordering::Equal => {}
            other => return other,
        }
        match al.cmp(&bl) {
            Ordering::Equal => {}
            other => return other,
        }
    }

    let len = a.suffixes.len().max(b.suffixes.len());
    for i in 0..len {
        // A missing suffix means "final release" (rank 4, number 0).
        let (ar, an) = a.suffixes.get(i).copied().unwrap_or((4, 0));
        let (br, bn) = b.suffixes.get(i).copied().unwrap_or((4, 0));
        match ar.cmp(&br) {
            Ordering::Equal => {}
            other => return other,
        }
        match an.cmp(&bn) {
            Ordering::Equal => {}
            other => return other,
        }
    }

    a.revision.cmp(&b.revision)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gt(a: &str, b: &str) {
        assert_eq!(compare(a, b), Ordering::Greater, "{} should be > {}", a, b);
        assert_eq!(compare(b, a), Ordering::Less, "{} should be < {}", b, a);
    }

    #[test]
    fn compares_numeric_components() {
        gt("2.12.3", "2.12.2");
        gt("1.0.1", "1.0");
        gt("1.10", "1.9");
        assert_eq!(compare("1.0", "1.0.0"), Ordering::Equal);
    }

    #[test]
    fn compares_suffixes() {
        gt("1.0", "1.0_rc1");
        gt("1.0_rc2", "1.0_rc1");
        gt("1.0_rc1", "1.0_beta1");
        gt("1.0_beta1", "1.0_alpha1");
        gt("1.0_p1", "1.0");
        gt("1.0_p2", "1.0_p1");
    }

    #[test]
    fn compares_revisions_and_letters() {
        gt("1.0-r1", "1.0");
        gt("1.0-r10", "1.0-r9");
        gt("1.0a", "1.0");
    }
}
