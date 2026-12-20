//! Minimal eclass set bundled with CIT.
//!
//! Ebuilds call `inherit <name>`, which sources `<name>.eclass`.  A real
//! Gentoo tree can be supplied with `--eclass-dir`; these files keep common
//! ebuilds building on a system that has no Portage installation.

use std::fs;
use std::path::Path;

const ECLASSES: &[(&str, &str)] = &[
    (
        "toolchain-funcs",
        include_str!("eclasses/toolchain-funcs.eclass"),
    ),
    ("flag-o-matic", include_str!("eclasses/flag-o-matic.eclass")),
    ("multilib", include_str!("eclasses/multilib.eclass")),
    ("autotools", include_str!("eclasses/autotools.eclass")),
    ("cmake", include_str!("eclasses/cmake.eclass")),
    ("meson", include_str!("eclasses/meson.eclass")),
    ("ninja-utils", include_str!("eclasses/ninja-utils.eclass")),
    (
        "multiprocessing",
        include_str!("eclasses/multiprocessing.eclass"),
    ),
    ("optfeature", include_str!("eclasses/optfeature.eclass")),
    ("desktop", include_str!("eclasses/desktop.eclass")),
    ("xdg", include_str!("eclasses/xdg.eclass")),
    (
        "bash-completion-r1",
        include_str!("eclasses/bash-completion-r1.eclass"),
    ),
    ("wrapper", include_str!("eclasses/wrapper.eclass")),
    ("systemd", include_str!("eclasses/systemd.eclass")),
    ("tmpfiles", include_str!("eclasses/tmpfiles.eclass")),
    ("user", include_str!("eclasses/user.eclass")),
    (
        "readme.gentoo-r1",
        include_str!("eclasses/readme.gentoo-r1.eclass"),
    ),
];

/// Write every bundled eclass into `dir`.
pub fn materialize(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("eclass dir: {}", e))?;
    for (name, content) in ECLASSES {
        fs::write(dir.join(format!("{}.eclass", name)), content)
            .map_err(|e| format!("write eclass {}: {}", name, e))?;
    }
    Ok(())
}

/// Copy one eclass into `dir` if it can be found in `sources`.
///
/// Returns `true` when a file was copied.  Used to keep the eclasses that an
/// ebuild actually inherited alongside the installed package so its `pkg_*`
/// hooks can source them later.
pub fn copy_from(sources: &[&Path], name: &str, dir: &Path) -> bool {
    for source in sources {
        let candidate = source.join(format!("{}.eclass", name));
        if candidate.is_file() {
            if let Ok(content) = fs::read(&candidate) {
                if fs::create_dir_all(dir).is_ok()
                    && fs::write(dir.join(format!("{}.eclass", name)), content).is_ok()
                {
                    return true;
                }
            }
        }
    }
    false
}
