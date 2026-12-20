//! Host architecture names for the package formats CIT understands.
//!
//! Every distribution spells the same CPU differently (`amd64` vs `x86_64`,
//! `arm64` vs `aarch64`). Keeping the mapping in one place means repository
//! URLs and package filenames follow the host instead of assuming x86_64.

/// Canonical name stored in CIT metadata (Rust's target architecture).
pub fn canonical() -> &'static str {
    std::env::consts::ARCH
}

/// Debian/dpkg architecture name.
pub fn debian() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "i386",
        "arm" => "armhf",
        "powerpc64" => "ppc64el",
        "s390x" => "s390x",
        "riscv64" => "riscv64",
        "loongarch64" => "loong64",
        other => other,
    }
}

/// Arch Linux / pacman architecture name.
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "x86" => "i686",
        "arm" => "armv7h",
        "riscv64" => "riscv64",
        other => other,
    }
}

/// RPM / Fedora architecture name.
pub fn rpm() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "x86" => "i686",
        "arm" => "armv7hl",
        "powerpc64" => "ppc64le",
        "s390x" => "s390x",
        "riscv64" => "riscv64",
        "loongarch64" => "loongarch64",
        other => other,
    }
}

/// Void Linux / XBPS architecture name.
pub fn xbps() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "x86" => "i686",
        "arm" => "armv7l",
        "powerpc64" => "ppc64le",
        "s390x" => "s390x",
        "riscv64" => "riscv64",
        other => other,
    }
}

/// Alpine / APK architecture name.
#[allow(dead_code)]
pub fn apk() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "x86" => "x86",
        "arm" => "armv7",
        "powerpc64" => "ppc64le",
        "s390x" => "s390x",
        "riscv64" => "riscv64",
        "loongarch64" => "loongarch64",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_never_empty() {
        for name in [canonical(), debian(), arch(), rpm(), xbps(), apk()] {
            assert!(!name.is_empty());
        }
    }

    #[test]
    fn x86_64_maps_to_the_expected_spellings() {
        if std::env::consts::ARCH != "x86_64" {
            return;
        }
        assert_eq!(debian(), "amd64");
        assert_eq!(arch(), "x86_64");
        assert_eq!(rpm(), "x86_64");
        assert_eq!(xbps(), "x86_64");
        assert_eq!(apk(), "x86_64");
    }
}
