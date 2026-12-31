//! How this application is replaced on Windows: one file, renamed over the old one.

use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use papershot_core::brand::{EDITION, NAME, VERSION};
use papershot_core::update;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
use windows::core::{HSTRING, PCWSTR, w};

pub struct System;

impl update::System for System {
    const NAME: &str = "windows";
    const ARCH: &str = "x64";

    fn replaceable(installed: &Path, data: &Path) -> bool {
        let long = |path: &Path| fs::canonicalize(path).unwrap_or_default();
        let (at, data) = (long(installed), long(data));
        let root = installed.ancestors().last().map(HSTRING::from);
        let fixed = |root: HSTRING| unsafe { GetDriveTypeW(&root) } == DRIVE_FIXED;
        // The new file has the rights of the data folder: elsewhere other users would lose theirs.
        let own = std::env::home_dir().and_then(|home| fs::canonicalize(home).ok());
        // Only within one volume the old name always has a program. Explorer starts one out of an
        // archive from the temporary folder.
        at.ancestors().last() == data.ancestors().last()
            && root.is_some_and(fixed)
            && own.is_some_and(|own| at.starts_with(own))
            && !at.starts_with(long(&std::env::temp_dir()))
    }

    fn unpack(file: &Path, stage: &Path) -> Option<PathBuf> {
        let program = stage.join(format!("{NAME}.exe"));
        fs::copy(file, &program).ok()?;
        Some(program)
    }

    fn seal(at: &Path) -> Option<String> {
        fs::read(at).ok().map(|bytes| update::sha256(&bytes))
    }

    fn installed() -> Option<PathBuf> {
        std::env::current_exe().ok()
    }

    fn version(at: &Path) -> Option<String> {
        let at = HSTRING::from(at);
        unsafe {
            let size = GetFileVersionInfoSizeW(&at, None);
            let mut block = vec![0u8; size as usize];
            GetFileVersionInfoW(&at, None, size, block.as_mut_ptr().cast()).ok()?;
            let (mut found, mut length) = (std::ptr::null_mut(), 0);
            let block = block.as_ptr().cast();
            if !VerQueryValueW(block, w!("\\"), &mut found, &mut length).as_bool() {
                return None;
            }
            let about = found.cast::<VS_FIXEDFILEINFO>().read_unaligned();
            let (high, low) = (about.dwFileVersionMS, about.dwFileVersionLS);
            Some(format!("{}.{}.{}", high >> 16, high & 0xffff, low >> 16))
        }
    }

    fn show(file: &Path) -> io::Result<()> {
        // Quoted here: Explorer does not take the whole argument in quotes.
        let select = format!("/select,\"{}\"", file.display());
        Command::new("explorer").raw_arg(select).spawn().map(drop)
    }

    fn keep_old(installed: &Path) -> io::Result<()> {
        let old = std::env::current_exe()?.with_file_name("previous.exe");
        fs::copy(installed, old).map(drop)
    }

    fn exchange(installed: &Path) -> io::Result<()> {
        fs::rename(std::env::current_exe()?, installed)
    }

    fn start(installed: &Path, argument: Option<&str>) -> io::Result<()> {
        Command::new(installed).args(argument).spawn().map(drop)
    }
}

/// Empty in a build that is not packaged.
const NOTICES: &str = include_str!(concat!(env!("OUT_DIR"), "/THIRD_PARTY.md"));

/// Corrects what only the installer writes, as an update replaces the program alone: the version in
/// the list of installed applications, and the notices beside the program.
pub fn correct_entry() {
    // The name is given by Inno Setup, for the `AppId` of setup.iss.
    let entry = HSTRING::from(format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{EDITION}_is1"
    ));
    let read = |name: PCWSTR| {
        let mut text = [0u16; 1024];
        let mut size = size_of_val(&text) as u32;
        let to = Some(text.as_mut_ptr().cast());
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &entry,
                name,
                RRF_RT_REG_SZ,
                None,
                to,
                Some(&mut size),
            )
        };
        let length = (size as usize / 2).saturating_sub(1);
        status
            .is_ok()
            .then(|| String::from_utf16_lossy(&text[..length]))
    };
    let real = |path: &Path| fs::canonicalize(path).ok();
    let own = std::env::current_exe().ok();
    let own = own.as_deref().and_then(Path::parent).and_then(real);
    let installed = read(w!("InstallLocation")).and_then(|path| real(Path::new(&path)));
    // Another copy of this edition is not what the entry is about.
    let Some(folder) = own.filter(|own| installed.as_ref() == Some(own)) else {
        return;
    };
    if read(w!("DisplayVersion")).is_some_and(|version| version != VERSION) {
        if !NOTICES.is_empty() {
            let _ = fs::write(folder.join("THIRD_PARTY.md"), NOTICES);
        }
        let version: Vec<_> = VERSION.encode_utf16().chain([0]).collect();
        let _ = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &entry,
                w!("DisplayVersion"),
                REG_SZ.0,
                Some(version.as_ptr().cast()),
                size_of_val(&version[..]) as u32,
            )
        };
    }
}
