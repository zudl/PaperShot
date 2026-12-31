use std::fs;
use std::io;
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

pub fn day(ms: u64) -> String {
    text(ms, "%a, %b %-d, %Y")
}

pub fn entries(history: &History, list: &List) -> Vec<Entry> {
    let captured = |ms| (day(ms), text(ms, "%H:%M"));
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

/// On any thread.
pub fn trash(path: &Path) -> io::Result<()> {
    if !path.try_exists()? {
        return Err(io::ErrorKind::NotFound.into());
    }
    let file = gio::File::for_path(path);
    file.trash(gio::Cancellable::NONE).map_err(io::Error::other)
}
