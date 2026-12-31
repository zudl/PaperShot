use std::cell::OnceCell;
use std::io;
use std::rc::Rc;

use papershot_core::ear::Ear;
use papershot_core::editor::{Command, Editor};
use papershot_core::geometry::{PixelRect, PixelSize, Point, Rect, Size};
use papershot_core::history::writer::Opened;
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::surface::{Surface, Window as _};
use papershot_core::tools::ToolSettings;

use crate::ear;
use crate::host::{self, Host, Kind, Monitor};

/// `quietly`: without the keyboard.
pub fn open(
    monitor: Monitor,
    quietly: bool,
    opened: Opened,
    keys: Rc<Keymap>,
    settings: ToolSettings,
    command: impl Fn(&Host<Editor>, Command) + 'static,
    closed: impl Fn() + 'static,
) -> io::Result<Host<Editor>> {
    let Opened {
        item,
        original,
        scale,
        ..
    } = opened;
    let title = item.output.file_stem().unwrap_or_default();
    let title = title.to_string_lossy().into_owned();
    let shown = Editor::first_shown(&item, original.size);
    let size = move |shown: PixelSize, monitor: Monitor| {
        Editor::window_size(shown, scale, logical_room(monitor))
    };
    let surface = Editor::new(Platform::Linux, keys, original, scale, item, settings);
    let kind = Kind::Capture {
        title: &title,
        smallest: Editor::SMALLEST,
        quiet: quietly,
    };
    let tab: Rc<OnceCell<Host<Ear>>> = Rc::default();
    let dragged = tab.clone();
    let command = move |host: &Host<Editor>, asked| match asked {
        Command::Drag(file) => {
            if let Some(tab) = dragged.get() {
                tab.update(|ear| ear.drag(file));
            }
        }
        Command::Fit(shown) => {
            if let Some(monitor) = monitor_of(host)
                && !host.is_maximized()
            {
                resize(host, monitor, size(shown, monitor));
            }
        }
        asked => command(host, asked),
    };
    let bounds = placed(monitor, size(shown, monitor));
    let host = Host::open(kind, bounds, surface, command, closed)?;
    let (editor, text) = (host.clone(), host::shared_drawing()?);
    let attached = ear::attach(&host, move |asked| {
        editor.update(|editor| editor.pull(asked, &*text));
    })?;
    let _ = tab.set(attached);
    if !quietly {
        host.show();
    }
    Ok(host)
}

/// The one with its middle, else the first.
pub fn monitor_of<S: Surface + 'static>(host: &Host<S>) -> Option<Monitor> {
    let own = Rect::from(host.bounds()?);
    let middle = Point::new(own.x + own.width / 2.0, own.y + own.height / 2.0);
    let all = host::monitors().ok()?;
    let mut with = all.iter();
    let with = with.find(|monitor| Rect::from(monitor.bounds).contains(middle));
    with.or(all.first()).copied()
}

pub fn logical_room(monitor: Monitor) -> Size {
    Size {
        width: f64::from(monitor.room.width) / monitor.scale,
        height: f64::from(monitor.room.height) / monitor.scale,
    }
}

/// In the middle of the room of `monitor`; `size` is logical.
pub fn placed(monitor: Monitor, size: Size) -> PixelRect {
    let room = monitor.room;
    let px = |logical: f64, most: u32| ((logical * monitor.scale).round() as u32).min(most);
    let (width, height) = (px(size.width, room.width), px(size.height, room.height));
    PixelRect {
        x: room.x + (room.width - width) as i32 / 2,
        y: room.y + (room.height - height) as i32 / 2,
        width,
        height,
    }
}

/// Around its middle, inside the room.
fn resize(host: &Host<Editor>, monitor: Monitor, size: Size) {
    let Some(old) = host.bounds() else {
        return;
    };
    let (new, room) = (placed(monitor, size), monitor.room);
    let along = |start: i32, before: u32, now: u32, first: i32, all: u32| {
        let start = start + (before as i32 - now as i32) / 2;
        start.min(first + all as i32 - now as i32).max(first)
    };
    host.place(PixelRect {
        x: along(old.x, old.width, new.width, room.x, room.width),
        y: along(old.y, old.height, new.height, room.y, room.height),
        ..new
    });
}
