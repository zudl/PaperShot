//! Start at login: a file in `~/.config/autostart`.

use std::fs;
use std::io;
use std::path::PathBuf;

use papershot_core::brand::{EDITION, NAME};

fn file() -> PathBuf {
    let folder = glib::user_config_dir().join("autostart");
    folder.join(format!("{EDITION}.desktop"))
}

fn text() -> io::Result<String> {
    let program = std::env::current_exe()?;
    let program = program.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName={NAME}\nExec=\"{program}\"\nIcon={EDITION}\n"
    ))
}

/// Whether it is on, and a note on it.
pub fn login() -> (bool, &'static str) {
    let Ok(text) = text() else {
        return (false, "Could not determine the application path.");
    };
    match fs::read_to_string(file()) {
        Ok(saved) if saved == text => (true, ""),
        // Changed by the tool of the desktop, or of a copy in another place.
        Ok(_) => (false, "Turn on to start this copy."),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (false, ""),
        Err(_) => (false, "Could not read the Start at login setting."),
    }
}

pub fn set_login(on: bool) -> Result<(), String> {
    let file = file();
    let changed = if on {
        let folder = file.parent().map_or(Ok(()), fs::create_dir_all);
        folder.and_then(|()| fs::write(&file, text()?))
    } else {
        match fs::remove_file(&file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        }
    };
    changed.map_err(|error| format!("Could not change Start at login. {error}"))
}
