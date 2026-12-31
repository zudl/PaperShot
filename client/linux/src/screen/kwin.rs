use std::collections::HashMap;
use std::io::{self, Read};

use gio::prelude::*;
use gio::{Cancellable, DBusCallFlags, UnixFDList};
use glib::Variant;
use glib::variant::Handle;
use papershot_core::geometry::PixelSize;

use super::Frame;
use super::x11::Output;
use crate::bus::session as bus;

/// Without a question: the `.desktop` file asks for the right. `None`: no KWin here, or it refuses.
pub fn frames(outputs: &[&Output]) -> Option<Vec<Frame>> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !desktop.split(':').any(|name| name == "KDE") {
        return None;
    }
    let frames: io::Result<_> = outputs.iter().map(|output| frame(output)).collect();
    frames
        .inspect_err(|error| eprintln!("no picture by KWin: {error}"))
        .ok()
}

fn frame(output: &Output) -> io::Result<Frame> {
    let (mut pipe, end) = io::pipe()?;
    let files = UnixFDList::new();
    files.append(&end).map_err(io::Error::other)?;
    drop(end);
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).map(|_| bytes)
    });
    let options = HashMap::from([
        ("native-resolution", true.to_variant()),
        // Ours are in the picture as those of others.
        ("hide-caller-windows", false.to_variant()),
    ]);
    let answer = bus()?.call_with_unix_fd_list_sync(
        Some("org.kde.KWin"),
        "/org/kde/KWin/ScreenShot2",
        "org.kde.KWin.ScreenShot2",
        "CaptureScreen",
        Some(&(output.name.as_str(), options, Handle(0)).to_variant()),
        None,
        DBusCallFlags::NONE,
        5000,
        Some(&files),
        Cancellable::NONE,
    );
    // The last writing end in this process: the reader waits for it.
    drop(files);
    let (about, _) = answer.map_err(io::Error::other)?;
    let bytes = reader
        .join()
        .map_err(|_| io::Error::other("the pipe broke"))??;
    let about = about.child_value(0);
    let about: HashMap<String, Variant> = about
        .get()
        .ok_or_else(|| io::Error::other("an unknown answer"))?;
    let number = |name: &str| about.get(name).and_then(Variant::get::<u32>);
    // `QImage::Format_RGB32`, `_ARGB32`, `_ARGB32_Premultiplied`: a screen has no transparency.
    let (Some(width), Some(height), Some(stride), Some(4..=6)) = (
        number("width"),
        number("height"),
        number("stride"),
        number("format"),
    ) else {
        return Err(io::Error::other(format!("an unknown picture: {about:?}")));
    };
    let size = PixelSize { width, height };
    let image = super::cast::image(size, &bytes, stride as usize, false)
        .ok_or_else(|| io::Error::other("the picture is cut"))?;
    let scale = about.get("scale").and_then(Variant::get::<f64>);
    Ok(Frame {
        display: output.display,
        image,
        scale: scale.unwrap_or(1.0),
    })
}
