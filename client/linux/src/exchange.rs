//! Clipboard and drag. What is copied stays until the application ends.

mod drag;
mod server;
mod transfer;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::channel;

use gio::prelude::FileExt;
use glib::MainContext;
use papershot_core::surface::Clip;

use crate::host::WindowId;
use server::{Data, Formats, order};

/// The right to fill the clipboard, until someone else does. On any thread.
#[derive(Debug)]
pub struct Claim {
    pub change: Option<isize>,
}

impl Claim {
    /// Empties the clipboard.
    pub fn new() -> io::Result<Self> {
        let change = order(|server| server.publish(None, nothing()))?;
        Ok(Self { change })
    }

    /// The clipboard keeps what it has until the file is there.
    pub fn later() -> Self {
        Self {
            change: Some(change()),
        }
    }

    /// The count after it; `None`: something newer was there.
    pub fn image(self, png: Arc<Vec<u8>>) -> io::Result<Option<isize>> {
        let formats = image(Data::Bytes(png));
        order(move |server| server.publish(self.change, formats))
    }

    pub fn files(self, files: &[PathBuf]) -> io::Result<Option<isize>> {
        let formats = copied_files(files)?;
        order(move |server| server.publish(self.change, formats))
    }
}

/// The count of the owners the clipboard has had.
pub fn change() -> isize {
    order(|server| server.count()).unwrap_or_default()
}

pub fn copy(clip: Clip) -> io::Result<()> {
    let formats = formats(clip)?;
    order(move |server| server.publish(None, formats)).map(|_| ())
}

/// As `copy`, for what was there at `change`; `None`: something newer was.
pub fn replace(change: isize, clip: Clip) -> io::Result<Option<isize>> {
    let formats = formats(clip)?;
    order(move |server| server.publish(Some(change), formats))
}

/// Empties the clipboard if it is still at `change`.
pub fn clear(change: isize) -> io::Result<Option<isize>> {
    order(move |server| server.publish(Some(change), nothing()))
}

/// From a press in `window`, on the main thread, which has let the pointer go; `done`: whether a
/// target took the files.
///
/// The window has to stay mapped until then, hidden by empty shapes: mutter ends a drag whose window
/// is gone.
pub fn drag(_: WindowId, files: &[PathBuf], done: impl FnOnce(bool) + 'static) -> io::Result<()> {
    let mut formats = vec![("text/uri-list", Data::from(uris(files)?))];
    if let [file] = files
        && file.extension().is_some_and(|kind| kind == "png")
    {
        formats.extend(image(Data::File(file.clone())));
    }
    formats.push((transfer::KIND, Data::Transfer(files.to_vec())));
    let (sender, taken) = channel();
    order(move |server| server.drag(formats, sender))?;
    MainContext::default().spawn_local(async move {
        let taken = gio::spawn_blocking(move || taken.recv().unwrap_or(false)).await;
        done(taken.unwrap_or(false));
    });
    Ok(())
}

fn formats(clip: Clip) -> io::Result<Formats> {
    Ok(match clip {
        Clip::Text(text) => {
            let text = Data::from(text);
            ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
                .map(|kind| (kind, text.clone()))
                .into()
        }
        Clip::Files(files) => copied_files(&files)?,
    })
}

fn image(png: Data) -> Formats {
    vec![("image/png", png)]
}

/// Klipper brings the last content back when a clipboard has no owner or no formats, unless it
/// takes what is there for a secret.
fn nothing() -> Formats {
    vec![(
        "x-kde-passwordManagerHint",
        Data::from("secret".to_string()),
    )]
}

fn copied_files(files: &[PathBuf]) -> io::Result<Formats> {
    let list = uris(files)?;
    let gnome = format!("copy\n{}", list.trim_end().replace("\r\n", "\n"));
    Ok(vec![
        ("text/uri-list", list.into()),
        ("x-special/gnome-copied-files", gnome.into()),
        (transfer::KIND, Data::Transfer(files.to_vec())),
    ])
}

fn uris(files: &[PathBuf]) -> io::Result<String> {
    let uri = |file: &PathBuf| -> io::Result<String> {
        let file: &Path = &std::path::absolute(file)?;
        Ok(format!("{}\r\n", gio::File::for_path(file).uri()))
    };
    files.iter().map(uri).collect()
}
