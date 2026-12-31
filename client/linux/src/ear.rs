use std::io;

use papershot_core::ear::{Command, Ear, SIZE};
use papershot_core::geometry::PixelRect;
use papershot_core::surface::{Surface, Window as _};
use papershot_core::title::Title;

use crate::editor::monitor_of;
use crate::host::{Host, Kind};

/// Below the title row of `owner`, which keeps it at its side.
pub fn attach<S: Surface + 'static>(
    owner: &Host<S>,
    command: impl Fn(Command) + 'static,
) -> io::Result<Host<Ear>> {
    let gone = || io::Error::from(io::ErrorKind::NotFound);
    let window = owner.window().ok_or_else(gone)?;
    let (bounds, left) = place(owner).ok_or_else(gone)?;
    let mut ear = Ear::new();
    ear.turn(left);
    let commands = move |_: &Host<Ear>, asked| command(asked);
    let ear = Host::open(Kind::Tab(window), bounds, ear, commands, || {})?;
    let (own, tab) = (ear.window().ok_or_else(gone)?, ear.clone());
    let kept = owner.clone();
    owner.keep_beside(own, move || {
        if let Some((bounds, left)) = place(&kept) {
            tab.place(bounds);
            tab.update(|ear| ear.turn(left));
        }
    });
    Ok(ear)
}

/// On the left when the display ends on the right, over the window when it ends there too; `true`:
/// left.
fn place<S: Surface + 'static>(owner: &Host<S>) -> Option<(PixelRect, bool)> {
    let frame = owner.bounds()?;
    let monitor = monitor_of(owner)?;
    let px = |logical: f64| (logical * monitor.scale).round() as i32;
    let (width, height) = (px(SIZE.width), px(SIZE.height));
    let start = monitor.room.x;
    let end = start + monitor.room.width as i32;
    let right = frame.x + frame.width as i32;
    let left = right + width > end && frame.x - width >= start;
    let bounds = PixelRect {
        x: if left {
            frame.x - width
        } else {
            right.min(end - width)
        },
        y: frame.y + px(Title::HEIGHT + 8.0),
        width: width as u32,
        height: height as u32,
    };
    Some((bounds, left))
}
