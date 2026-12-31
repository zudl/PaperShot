//! The package belongs to root: an update is checked and offered, never exchanged.

use std::io;
use std::path::{Path, PathBuf};

use papershot_core::brand::VERSION;
use papershot_core::update;

use crate::bus;

pub struct System;

impl update::System for System {
    /// A package is of one processor, and a manifest of one package.
    const NAME: &str = if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux"
    };
    const BY_HAND: &str = "install the package";
    const ARCH: &str = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };

    fn replaceable(_: &Path, _: &Path) -> bool {
        false
    }

    fn unpack(_: &Path, _: &Path) -> Option<PathBuf> {
        None
    }

    fn seal(_: &Path) -> Option<String> {
        None
    }

    fn installed() -> Option<PathBuf> {
        std::env::current_exe().ok()
    }

    fn version(_: &Path) -> Option<String> {
        Some(VERSION.into())
    }

    fn show(file: &Path) -> io::Result<()> {
        bus::show_files(&[file.to_owned()])
    }

    fn exchange(_: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn start(_: &Path, _: Option<&str>) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
