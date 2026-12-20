//! Citadel package manager library.
//!
//! The `cit`, `cit-bootstrap` and `cit-chroot` binaries share these modules.
//! Keeping them in a library target means the installer does not duplicate
//! repository, download and package-format logic.

pub mod arch;
pub mod citadel;
pub mod citpkg;
pub mod citstrap;
pub mod cli;
pub mod compat;
pub mod config;
pub mod fetch;
pub mod hooks;
pub mod init;
pub mod install;
pub mod pkgmeta;
pub mod registry;
pub mod repo;
pub mod resolver;
pub mod source;
pub mod spec;
pub mod ui;
pub mod utils;
