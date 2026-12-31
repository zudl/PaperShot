use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_core_graphics::{CGAssociateMouseAndMouseCursorPosition, CGWarpMouseCursorPosition};
use papershot_core::canvas::Image;
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::overlay::{self, Command, Overlay};
use papershot_core::tools::ToolSettings;

use crate::capture::{Display, Shot};
use crate::host::{Host, Kind, keys, overlay_window};

const HANG_TIMEOUT: Duration = Duration::from_secs(10);

/// The open overlays; dropping it closes them.
pub struct Selection {
    pub overlays: overlay::Selection<u32, Host<Overlay>>,
    frames: Vec<(Display, Image)>,
    open: Arc<AtomicBool>,
}

impl Selection {
    pub fn open(
        mtm: MainThreadMarker,
        mut shots: Vec<Shot>,
        mut windows: Vec<(u32, Retained<NSWindow>)>,
        keymap: &Rc<Keymap>,
        annotate: Option<ToolSettings>,
        command: fn(Display, Command),
        closed: fn(),
    ) -> Self {
        let held = Rc::new(Cell::new(keys::held()));
        let mut overlays = overlay::Selection::new(annotate.is_some());
        // The window opened last gets the keyboard.
        shots.sort_by_key(|shot| shot.display.pointer().is_some());
        let frames = shots.into_iter().map(|shot| {
            let display = shot.display;
            let surface = Overlay::new(
                shot.image.clone(),
                shot.windows,
                Platform::Mac,
                keymap.clone(),
                held.clone(),
                display.pointer(),
                annotate.clone(),
            );
            let made = windows.iter().position(|(id, _)| *id == display.id);
            let window = made.map(|index| windows.swap_remove(index).1);
            let window = window.unwrap_or_else(|| overlay_window(mtm, display.frame));
            let host = Host::open(
                mtm,
                Kind::Overlay(window),
                display.frame,
                surface,
                move |host, asked| match asked {
                    Command::TakeKeyboard => {
                        if let Some(window) = host.window() {
                            window.makeKeyWindow();
                        }
                    }
                    Command::MovePointer(to) => {
                        CGWarpMouseCursorPosition(display.to_global(to));
                        // Else the system ignores the mouse for a quarter of a second.
                        CGAssociateMouseAndMouseCursorPosition(true);
                    }
                    asked => command(display, asked),
                },
                closed,
            );
            overlays.add(display.id, host);
            (display, shot.image)
        });
        let frames = frames.collect();

        let open = Arc::new(AtomicBool::new(true));
        watch(open.clone());
        Self {
            overlays,
            frames,
            open,
        }
    }

    pub fn frame(&self, id: u32) -> Option<(Display, Image)> {
        let mut frames = self.frames.iter();
        frames.find(|(display, _)| display.id == id).cloned()
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        self.open.store(false, Ordering::Relaxed);
        self.overlays.close();
    }
}

/// The overlays cover every monitor, so a hang under them would lock the user out: then the
/// process ends, and its windows with it.
fn watch(open: Arc<AtomicBool>) {
    thread::spawn(move || {
        while open.load(Ordering::Relaxed) {
            let (answer, answered) = mpsc::channel();
            DispatchQueue::main().exec_async(move || {
                let _ = answer.send(());
            });
            if answered.recv_timeout(HANG_TIMEOUT).is_err() && open.load(Ordering::Relaxed) {
                std::process::abort();
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}
