//! Pictures of the screen: KWin's `ScreenShot2`, else the ScreenCast portal with a kept permission,
//! else its Screenshot, in an X11 session the X server. Our own windows are in them.

mod cast;
mod kwin;
mod portal;
mod x11;

use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Duration;

use glib::MainContext;
use papershot_core::canvas::Image;
use papershot_core::geometry::PixelSize;

use crate::host::Display;
use x11::Output;

pub use portal::Session;

/// In the pixels of the monitor itself.
#[derive(Clone)]
pub struct Frame {
    pub display: Display,
    pub image: Image,
    /// Pixels of the image per point.
    pub scale: f64,
}

/// A monitor as a stream of PipeWire, until dropped.
pub struct Cast {
    pub pipewire: OwnedFd,
    pub node: u32,
    /// Of the frames.
    pub size: PixelSize,
    pub scale: f64,
    /// Ends the stream when dropped. `None`: a stream of a test.
    pub session: Option<Session>,
}

/// `data`: where the token of the permission is kept.
pub fn start(data: &Path) {
    portal::keep_tokens(data);
}

/// Of `only`, else of all monitors. `done` on the main thread: the system may ask the user first.
pub fn frames(only: Option<Display>, done: impl FnOnce(io::Result<Vec<Frame>>) + 'static) {
    MainContext::default().spawn_local(async move {
        let frames = gio::spawn_blocking(move || take(only)).await;
        done(frames.unwrap_or_else(|_| Err(io::Error::other("the capture failed"))));
    });
}

/// Waits until windows that have closed are off the screen.
pub fn settle() {
    // No compositor tells. GNOME and KWin fade closed windows out in 150 ms.
    let fades = if wayland() { 200 } else { 35 };
    std::thread::sleep(Duration::from_millis(fades));
}

/// Blocks while the system asks the user: not on the main thread. `cursor`: the pointer is in it.
pub fn cast(display: Display, cursor: bool) -> io::Result<Cast> {
    if !wayland() {
        let why = "Recording needs a Wayland session.";
        return Err(io::Error::new(io::ErrorKind::Unsupported, why));
    }
    let outputs = x11::outputs()?;
    let granted = portal::open(&outputs, &wanted(&outputs, Some(display))?, cursor)?;
    let source = granted.sources.iter().find(|one| one.display == display);
    let source = source.ok_or_else(|| io::Error::other("the monitor is not in the stream"))?;
    let first = cast::pictures(granted.session.pipewire()?, &[source.node])?;
    let size = first[0].size;
    Ok(Cast {
        pipewire: granted.session.pipewire()?,
        node: source.node,
        size,
        scale: f64::from(size.width) / f64::from(source.width),
        session: Some(granted.session),
    })
}

fn take(only: Option<Display>) -> io::Result<Vec<Frame>> {
    if !wayland() {
        return x11::frames(only);
    }
    let outputs = x11::outputs()?;
    let wanted = wanted(&outputs, only)?;
    if let Some(frames) = kwin::frames(&wanted) {
        return Ok(frames);
    }
    match streamed(&outputs, &wanted) {
        // The user said no: another question is not the answer.
        Err(error) if error.kind() != io::ErrorKind::PermissionDenied => {
            eprintln!("no picture by a stream: {error}");
            portal::screenshot(&outputs, &wanted)
        }
        frames => frames,
    }
}

fn streamed(outputs: &[Output], wanted: &[&Output]) -> io::Result<Vec<Frame>> {
    let mut granted = portal::open(outputs, wanted, false)?;
    granted
        .sources
        .retain(|source| wanted.iter().any(|one| one.display == source.display));
    let nodes: Vec<_> = granted.sources.iter().map(|source| source.node).collect();
    let images = cast::pictures(granted.session.pipewire()?, &nodes)?;
    let frames = granted.sources.iter().zip(images);
    Ok(frames
        .map(|(source, image)| Frame {
            display: source.display,
            scale: f64::from(image.size.width) / f64::from(source.width),
            image,
        })
        .collect())
}

fn wanted(outputs: &[Output], only: Option<Display>) -> io::Result<Vec<&Output>> {
    let wanted: Vec<_> = outputs
        .iter()
        .filter(|output| only.is_none_or(|only| only == output.display))
        .collect();
    if wanted.is_empty() {
        return Err(io::Error::other("the monitor is gone"));
    }
    Ok(wanted)
}

fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}
