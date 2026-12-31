//! How this application is replaced on macOS: the whole bundle, by exchanging it with the new one.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use papershot_core::update;

pub struct System;

impl update::System for System {
    const NAME: &str = "macos";
    const ARCH: &str = "universal";

    fn replaceable(bundle: &Path, data: &Path) -> bool {
        let (Ok(about), Ok(data)) = (fs::symlink_metadata(bundle), fs::metadata(data)) else {
            return false;
        };
        let own =
            about.is_dir() && about.uid() == unsafe { libc::getuid() } && about.mode() & 0o022 == 0;
        // Translocated: the system runs a copy, the application itself is elsewhere.
        let passing = bundle.to_string_lossy().contains("/AppTranslocation/")
            || fs::canonicalize(std::env::temp_dir()).is_ok_and(|temp| bundle.starts_with(temp));
        // Only within one volume there is an exchange.
        own && !passing && about.dev() == data.dev() && is_local(bundle) && may_write(bundle)
    }

    fn unpack(file: &Path, stage: &Path) -> Option<PathBuf> {
        let mut ditto = Command::new("/usr/bin/ditto");
        output(ditto.args(["-x", "-k"]).arg(file).arg(stage))?;
        // In the folder of the archive, beside the licences, or without a folder.
        let inside = |at: &Path| fs::read_dir(at).into_iter().flatten().flatten();
        let top = inside(stage).map(|entry| entry.path());
        let bundle = top
            .flat_map(|path| {
                inside(&path)
                    .map(|entry| entry.path())
                    .chain([path.clone()])
            })
            .find(|path| path.extension().is_some_and(|ending| ending == "app"))?;
        let program = property(&bundle, "CFBundleExecutable")?;
        Some(bundle.join("Contents/MacOS").join(program))
    }

    fn seal(at: &Path) -> Option<String> {
        let at = bundle(at).unwrap_or_else(|| at.into());
        let told = output(codesign().args(["-d", "-vvv"]).arg(at))?;
        let hash = told.lines().find_map(|line| line.strip_prefix("CDHash="));
        hash.map(str::to_owned)
    }

    /// Else the permissions of the system and the sign-in would be lost.
    fn accepts(program: &Path, installed: &Path) -> bool {
        let told = output(codesign().args(["-d", "-r-"]).arg(installed)).unwrap_or_default();
        let Some((_, rest)) = told.split_once("designated => ") else {
            return false;
        };
        let requirement = format!("={}", rest.lines().next().unwrap_or_default());
        let mut verify = codesign();
        verify.args(["--verify", "--strict", "-R", &requirement]);
        bundle(program).is_some_and(|new| output(verify.arg(new)).is_some())
    }

    fn installed() -> Option<PathBuf> {
        bundle(&fs::canonicalize(std::env::current_exe().ok()?).ok()?)
    }

    fn version(at: &Path) -> Option<String> {
        let bundle = bundle(at).unwrap_or_else(|| at.into());
        property(&bundle, "CFBundleShortVersionString")
    }

    fn show(file: &Path) -> io::Result<()> {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-R").arg(file).status().map(drop)
    }

    fn exchange(installed: &Path) -> io::Result<()> {
        let new = Self::installed().ok_or(io::ErrorKind::NotFound)?;
        let (new, old) = (path(&new)?, path(installed)?);
        match unsafe { libc::renamex_np(new.as_ptr(), old.as_ptr(), libc::RENAME_SWAP) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn start(installed: &Path, argument: Option<&str>) -> io::Result<()> {
        let mut open = Command::new("/usr/bin/open");
        open.arg(installed);
        if let Some(argument) = argument {
            open.args(["--args", argument]);
        }
        // For a moment after its end the system takes the old process for this application, and
        // opens nothing.
        for _ in 0..40 {
            if open.status()?.success() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err(io::Error::other("The system does not open it."))
    }
}

fn bundle(program: &Path) -> Option<PathBuf> {
    let bundle = program.ancestors().nth(3)?;
    let named = bundle.extension().is_some_and(|ending| ending == "app");
    named.then(|| bundle.into())
}

fn codesign() -> Command {
    Command::new("/usr/bin/codesign")
}

fn property(bundle: &Path, name: &str) -> Option<String> {
    let mut plutil = Command::new("/usr/bin/plutil");
    plutil.args(["-extract", name, "raw", "-o", "-"]);
    let value = output(plutil.arg(bundle.join("Contents/Info.plist")))?;
    Some(value.trim().into())
}

/// With what it says as errors: codesign describes there. `None`: it failed.
fn output(command: &mut Command) -> Option<String> {
    let output = command.output().ok()?;
    let said = [output.stdout, output.stderr].concat();
    let said = output.status.success().then_some(said)?;
    String::from_utf8(said).ok()
}

fn path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn may_write(bundle: &Path) -> bool {
    let folder = bundle.parent().and_then(|folder| path(folder).ok());
    folder.is_some_and(|folder| unsafe { libc::access(folder.as_ptr(), libc::W_OK) } == 0)
}

fn is_local(at: &Path) -> bool {
    let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
    path(at).is_ok_and(|at| unsafe { libc::statfs(at.as_ptr(), &mut volume) } == 0)
        && volume.f_flags & libc::MNT_LOCAL as u32 != 0
}
