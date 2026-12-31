use std::cell::OnceCell;
use std::rc::Rc;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSScreen, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use papershot_core::ear::Ear;
use papershot_core::editor::{Command, Editor};
use papershot_core::geometry::Size;
use papershot_core::history::writer::Opened;
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::surface::Window;
use papershot_core::tools::ToolSettings;

use crate::canvas::CoreText;
use crate::capture::Display;
use crate::ear;
use crate::host::{Host, Kind};

/// On `display`, else on that of the active window.
pub fn open(
    mtm: MainThreadMarker,
    display: Option<Display>,
    opened: Opened,
    keymap: Rc<Keymap>,
    settings: ToolSettings,
    command: impl Fn(&Host<Editor>, Command) + 'static,
    closed: impl Fn() + 'static,
) -> Host<Editor> {
    let Opened {
        item,
        original,
        scale,
        ..
    } = opened;
    let screen = display.and_then(|display| display.screen(mtm));
    let screen = screen.or_else(|| NSScreen::mainScreen(mtm));
    let shown = Editor::first_shown(&item, original.size);
    let fit = |_, room| Editor::window_size(shown, scale, room);
    let frame = beside_others(mtm, centred_on(screen, Size::default(), fit));
    let title = item.output.file_stem().unwrap_or_default();
    let title = title.to_string_lossy().into_owned();
    let surface = Editor::new(Platform::Mac, keymap, original, scale, item, settings);
    let kind = Kind::Capture { title: &title };
    let tab: Rc<OnceCell<Host<Ear>>> = Rc::default();
    let dragged = tab.clone();
    let command = move |host: &Host<Editor>, asked| match asked {
        Command::Drag(file) => {
            if let Some(tab) = dragged.get() {
                tab.update(|ear| ear.drag(file));
            }
        }
        Command::Fit(shown) => {
            if let Some(window) = host.window().filter(|window| !window.isZoomed()) {
                resize(&window, |room| Editor::window_size(shown, scale, room));
            }
        }
        asked => command(host, asked),
    };
    let gone = tab.clone();
    let closed = move || {
        if let Some(tab) = gone.get() {
            Window::close(tab);
        }
        closed();
    };
    let host = Host::open(mtm, kind, frame, surface, command, closed);
    if let Some(window) = host.window() {
        window.setContentMinSize(ns_size(Editor::SMALLEST));
    }
    let editor = host.clone();
    let attached = ear::attach(mtm, &host, move |asked| {
        editor.update(|editor| editor.pull(asked, &CoreText));
    });
    if let Some(attached) = attached {
        let _ = tab.set(attached);
    }
    host
}

fn resize(window: &NSWindow, fit: impl FnOnce(Size) -> Size) {
    let Some(screen) = window.screen() else {
        return;
    };
    let (room, old) = (screen.visibleFrame(), window.frame());
    let size = ns_size(fit(Size {
        width: room.size.width,
        height: room.size.height,
    }));
    let place = |start: f64, length: f64, new: f64, first: f64, all: f64| {
        let start = start + (length - new) / 2.0;
        start.min(first + all - new).max(first).round()
    };
    let origin = NSPoint::new(
        place(
            old.origin.x,
            old.size.width,
            size.width,
            room.origin.x,
            room.size.width,
        ),
        place(
            old.origin.y,
            old.size.height,
            size.height,
            room.origin.y,
            room.size.height,
        ),
    );
    window.setFrame_display(NSRect::new(origin, size), false);
}

/// Not right over a window that stays.
pub fn beside_others(mtm: MainThreadMarker, mut frame: NSRect) -> NSRect {
    const STEP: f64 = 24.0;
    let windows = NSApplication::sharedApplication(mtm).windows();
    let top = |frame: NSRect| (frame.origin.x, frame.origin.y + frame.size.height);
    let taken = |frame| {
        let mut shown = windows.iter().filter(|window| window.isVisible());
        shown.any(|window| top(window.frame()) == top(frame))
    };
    while taken(frame) {
        frame.origin.x += STEP;
        frame.origin.y -= STEP;
    }
    frame
}

pub fn ns_size(size: Size) -> NSSize {
    NSSize::new(size.width, size.height)
}

pub fn centred(mtm: MainThreadMarker, size: Size, fit: impl FnOnce(Size, Size) -> Size) -> NSRect {
    centred_on(NSScreen::mainScreen(mtm), size, fit)
}

pub fn centred_on(
    screen: Option<Retained<NSScreen>>,
    size: Size,
    fit: impl FnOnce(Size, Size) -> Size,
) -> NSRect {
    let room = screen.map_or(NSRect::new(NSPoint::ZERO, ns_size(size)), |screen| {
        screen.visibleFrame()
    });
    let screen = Size {
        width: room.size.width,
        height: room.size.height,
    };
    let Size { width, height } = fit(size, screen);
    let origin = NSPoint::new(
        (room.origin.x + (room.size.width - width) / 2.0).round(),
        (room.origin.y + (room.size.height - height) / 2.0).round(),
    );
    NSRect::new(origin, NSSize::new(width, height))
}
