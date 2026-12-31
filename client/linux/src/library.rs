use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::rc::Rc;

use gio::prelude::FileExt;
use glib::DateTime;
use papershot_core::cloud::List;
use papershot_core::geometry::PixelSize;
use papershot_core::gif;
use papershot_core::history::{History, now};
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::library::{self, Command, Entry, Library, Thumbnail, duration};
use papershot_core::surface::Window as _;

use crate::editor::{logical_room, placed};
use crate::host::{Host, Kind, Monitor};
use crate::{canvas, media};

pub fn open(
    monitor: Monitor,
    keys: Rc<Keymap>,
    command: impl Fn(Command) + 'static,
    closed: impl Fn() + 'static,
) -> io::Result<Host<Library>> {
    let host = Host::open(
        Kind::Window {
            title: "Library",
            smallest: Library::SMALLEST,
        },
        placed(monitor, Library::fit(logical_room(monitor))),
        Library::new(Platform::Linux, keys),
        move |_, asked| command(asked),
        closed,
    )?;
    host.show();
    Ok(host)
}

fn text(ms: u64, format: &str) -> String {
    let time = DateTime::from_unix_local((ms / 1000) as i64);
    let text = time.and_then(|time| time.format(format));
    text.map_or_else(|_| String::new(), Into::into)
}

pub fn moment(ms: u64) -> (String, String) {
    (text(ms, "%b %-d"), text(ms, "%H:%M"))
}

pub fn entries(history: &History, list: &List) -> Vec<Entry> {
    let captured = |ms| (text(ms, "%a, %b %-d, %Y"), text(ms, "%H:%M"));
    library::entries(history, list, now(), captured, |ms| moment(ms).0)
}

pub fn thumbnail(file: &Path, size: PixelSize) -> Thumbnail {
    let kind = file.extension().and_then(|kind| kind.to_str());
    let shown = |image| canvas::shrink(&image, size).ok();
    let (image, seconds) = match kind {
        // The small pictures of the server.
        Some("jpg") => {
            let image = fs::read(file).and_then(|bytes| canvas::decode_jpeg(&bytes));
            (image.ok().and_then(shown), None)
        }
        Some("png") => {
            let bytes = fs::read(file);
            let image = bytes.and_then(|bytes| canvas::decode(&bytes)).ok();
            (image.and_then(|(image, _)| shown(image)), None)
        }
        Some("gif") => {
            let first = gif::Preview::open(file).and_then(|mut preview| preview.picture(0));
            let length = gif::timeline(file).map(|line| line.range().end as f64 / 1e9);
            (first.ok().and_then(shown), length.ok())
        }
        _ => match media::still(file, size) {
            Ok((image, seconds)) => (Some(image), Some(seconds)),
            Err(_) => (None, None),
        },
    };
    Thumbnail {
        image,
        duration: seconds.and_then(duration),
    }
}

/// Never replaces a file at `to`.
pub fn publish(temp: &Path, to: &Path) -> io::Result<()> {
    let [old, new] = [temp, to].map(|path| CString::new(path.as_os_str().as_bytes()));
    let (old, new, here) = (old?, new?, libc::AT_FDCWD);
    let only_new = libc::RENAME_NOREPLACE;
    if unsafe { libc::renameat2(here, old.as_ptr(), here, new.as_ptr(), only_new) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EINVAL) {
        return Err(error);
    }
    // A disk that cannot, as one of the network: a file that comes in this moment is lost.
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(temp, to),
        Err(error) => Err(error),
    }
}

/// On any thread.
pub fn trash(path: &Path) -> io::Result<()> {
    if !path.try_exists()? {
        return Err(io::ErrorKind::NotFound.into());
    }
    let file = gio::File::for_path(path);
    file.trash(gio::Cancellable::NONE).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_never_replaces_one() {
        let root = std::env::temp_dir().join(format!("shot-publish-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let [temp, to] = ["temp", "to"].map(|name| root.join(name));
        fs::write(&temp, "ours").unwrap();
        fs::write(&to, "theirs").unwrap();
        let taken = publish(&temp, &to).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"theirs");
        fs::remove_file(&to).unwrap();
        publish(&temp, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"ours");
        assert!(!temp.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
