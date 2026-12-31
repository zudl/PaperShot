use std::cell::OnceCell;
use std::rc::Rc;

use papershot_core::ear::Ear;
use papershot_core::editor::{Command, Editor};
use papershot_core::geometry::{PixelRect, PixelSize, Size};
use papershot_core::history::writer::Opened;
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::surface::Window as _;
use papershot_core::tools::ToolSettings;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

use crate::ear;
use crate::host::{self, Host, Kind};

/// `quietly`: without the keyboard.
pub(crate) fn open(
    monitor: HMONITOR,
    quietly: bool,
    opened: Opened,
    keymap: Rc<Keymap>,
    settings: ToolSettings,
    command: impl Fn(&Host<Editor>, Command) + 'static,
    closed: impl Fn() + 'static,
) -> Result<Host<Editor>> {
    let Opened { item, original, .. } = opened;
    let title = item.output.file_stem().unwrap_or_default();
    let title = title.to_string_lossy().into_owned();
    // The files carry no scale: that of the monitor gives lines the width they have in the
    // overlay.
    let scale = host::scale_of(monitor)?;
    let bounds = centred(monitor, Editor::first_shown(&item, original.size))?;
    let surface = Editor::new(Platform::Windows, keymap, original, scale, item, settings);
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
            if let Some(window) = host.window() {
                // Else it keeps the size it has: the picture is shown in it all the same.
                let _ = resize(window, shown);
            }
        }
        asked => command(host, asked),
    };
    let host = Host::open(kind, bounds, surface, command, closed)?;
    let (editor, text) = (host.clone(), host::shared_drawing()?);
    let attached = ear::attach(&host, move |asked| {
        editor.update(|editor| editor.pull(asked, &*text));
    })?;
    if let Some(attached) = attached {
        let _ = tab.set(attached);
    }
    if !quietly {
        host.show();
    }
    Ok(host)
}

fn centred(monitor: HMONITOR, shown: PixelSize) -> Result<PixelRect> {
    placed(monitor, |scale, room| {
        Editor::window_size(shown, scale, room)
    })
}

/// In the middle; `fit` gets the scale and the room of the monitor.
pub(crate) fn placed(monitor: HMONITOR, fit: impl FnOnce(f64, Size) -> Size) -> Result<PixelRect> {
    let scale = host::scale_of(monitor)?;
    let room = host::work_area(monitor)?;
    let room = Size {
        width: f64::from(room.width) / scale,
        height: f64::from(room.height) / scale,
    };
    host::centred(monitor, fit(scale, room), WS_OVERLAPPEDWINDOW)
}

fn resize(window: HWND, shown: PixelSize) -> Result<()> {
    if unsafe { IsZoomed(window) }.as_bool() {
        return Ok(());
    }
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let room = host::work_area(monitor)?;
    let PixelRect { width, height, .. } = centred(monitor, shown)?;
    let (width, height) = (width as i32, height as i32);
    let mut old = RECT::default();
    unsafe { GetWindowRect(window, &mut old)? };
    let place = |start: i32, end: i32, new: i32, first: i32, all: u32| {
        let start = (start + end - new) / 2;
        start.min(first + all as i32 - new).max(first)
    };
    let x = place(old.left, old.right, width, room.x, room.width);
    let y = place(old.top, old.bottom, height, room.y, room.height);
    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
    unsafe { SetWindowPos(window, None, x, y, width, height, flags) }
}
