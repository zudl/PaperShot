use std::cell::Cell;
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSRunningApplication, NSStatusWindowLevel, NSWindow, NSWindowStyleMask, NSWorkspace,
};

use super::Panel;
use crate::capture::windows;

/// The next capture replaces a window: the icon must not blink between them.
const LINGER: Duration = Duration::from_millis(700);

#[derive(Default)]
pub struct Ivars {
    /// The keyboard was given to it on purpose.
    asked: Cell<bool>,
    /// The application that was active before this window came up.
    from: Cell<Option<i32>>,
}

thread_local! {
    /// A window has just gone, and the application it came up over. Settled after the event: a
    /// window that opens in its place takes this over.
    static GONE: Cell<Option<Option<i32>>> = const { Cell::new(None) };
    static LAST: Cell<isize> = const { Cell::new(0) };
}

define_class!(
    /// The overlay has the keyboard while another application stays active, and AppKit gives it on
    /// to any window of this one when the overlay closes: the next `⌘V` would not reach that
    /// application.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShotWindow"]
    #[ivars = Ivars]
    pub struct OrdinaryWindow;

    impl OrdinaryWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            self.ivars().asked.get() || is_active()
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            self.ivars().asked.set(false);
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
        }
    }
);

/// By the system: `NSApplication` can take itself for active when it is not, after a refused
/// activation at launch, and then its own activation does nothing.
pub fn is_active() -> bool {
    NSRunningApplication::currentApplication().isActive()
}

pub fn is_of_capture(window: &NSWindow) -> bool {
    let mask = window.styleMask();
    mask.contains(NSWindowStyleMask::FullSizeContentView)
}

pub fn give_keyboard(window: &NSWindow) {
    let app = NSApplication::sharedApplication(window.mtm());
    let gone = GONE.take().flatten();
    if let Some(window) = window.downcast_ref::<OrdinaryWindow>() {
        opened(window.mtm());
        window.ivars().asked.set(true);
        let from = if is_active() {
            let before = app.mainWindow().filter(|before| is_of_capture(before));
            let before = before.and_then(|before| before.downcast::<OrdinaryWindow>().ok());
            gone.or_else(|| before?.ivars().from.get())
        } else {
            let front = NSWorkspace::sharedWorkspace().frontmostApplication();
            front.map(|front| front.processIdentifier())
        };
        window.ivars().from.set(from);
    }
    window.makeKeyAndOrderFront(None);
    activate(&app);
}

pub fn activate(app: &NSApplication) {
    // `activate` only asks, and the active application may refuse.
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    if !is_active() {
        NSRunningApplication::currentApplication()
            .activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
    }
}

pub fn took_keyboard(window: &NSWindow) {
    if window.downcast_ref::<OrdinaryWindow>().is_some() {
        LAST.set(window.windowNumber());
    }
}

/// Before the first window: without the icon the system does not know it as one to switch to.
pub fn opened(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    if app.activationPolicy() != NSApplicationActivationPolicy::Regular {
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    }
}

pub fn left(window: &NSWindow) {
    let own = window.downcast_ref::<OrdinaryWindow>();
    let from = own.and_then(|window| window.ivars().from.take());
    GONE.set(Some(from.or(GONE.take().flatten())));
    DispatchQueue::main().exec_async(|| {
        if let (Some(from), Some(mtm)) = (GONE.take(), MainThreadMarker::new()) {
            give_keyboard_back(mtm, from);
        }
    });
    if own.is_some() {
        hide_icon_later();
    }
}

fn hide_icon_later() {
    let hide = || {
        let mtm = MainThreadMarker::new().expect("main queue");
        let app = NSApplication::sharedApplication(mtm);
        // It would take the keyboard from a selection.
        let selecting = |window: Retained<NSWindow>| {
            let panel = window.downcast::<Panel>();
            panel.is_ok_and(|panel| panel.isVisible() && panel.canBecomeKeyWindow())
        };
        if !ordinary(mtm).is_empty() {
            return;
        }
        // Then the system gives the front to an application with an icon, if the one there has none.
        let front = NSWorkspace::sharedWorkspace().frontmostApplication();
        let bare = front.is_some_and(|front| {
            front != NSRunningApplication::currentApplication()
                && front.activationPolicy() != NSApplicationActivationPolicy::Regular
        });
        if bare || app.windows().iter().any(selecting) {
            return hide_icon_later();
        }
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    };
    let when = DispatchTime::try_from(LINGER).expect("a short time");
    let _ = DispatchQueue::main().after(when, hide);
}

/// Open ones, also in the Dock; not those out of the way of a drag.
fn ordinary(mtm: MainThreadMarker) -> Vec<Retained<OrdinaryWindow>> {
    let windows = NSApplication::sharedApplication(mtm).windows();
    let windows = windows.iter().filter_map(|window| window.downcast().ok());
    windows
        .filter(|window: &Retained<OrdinaryWindow>| window.isVisible() || window.isMiniaturized())
        .collect()
}

fn last(windows: &[Retained<OrdinaryWindow>]) -> Option<&OrdinaryWindow> {
    let last = windows
        .iter()
        .find(|window| window.windowNumber() == LAST.get());
    last.or(windows.first()).map(|window| &**window)
}

pub fn bring_forward(mtm: MainThreadMarker) {
    let windows = ordinary(mtm);
    for window in &windows {
        if window.isMiniaturized() {
            window.deminiaturize(None);
        }
        window.orderFront(None);
    }
    if let Some(last) = last(&windows) {
        give_keyboard(last);
    }
}

/// `⌘Tab` alone leaves a window in the Dock there, and the keyboard with nobody.
pub fn activated(mtm: MainThreadMarker) {
    let windows = ordinary(mtm);
    let shown = windows.iter().any(|window| window.isVisible());
    let Some(last) = last(&windows) else {
        return;
    };
    if !shown {
        last.deminiaturize(None);
        last.makeKeyAndOrderFront(None);
    } else if NSApplication::sharedApplication(mtm).keyWindow().is_none() && last.isVisible() {
        last.makeKeyWindow();
    }
}

/// The user works elsewhere now: a window that closes later has nobody to go back to.
pub fn deactivated(mtm: MainThreadMarker) {
    for window in ordinary(mtm) {
        window.ivars().from.set(None);
    }
}

/// To `from`, else to the application in front when no window here can take it: an active
/// application without a window keeps the keyboard, and the next `⌘V` is lost.
fn give_keyboard_back(mtm: MainThreadMarker, from: Option<i32>) {
    let app = NSApplication::sharedApplication(mtm);
    // The status item has a window too.
    let takes_keys = |window: &NSWindow| {
        window.isVisible()
            && window.alphaValue() > 0.0
            && window.canBecomeKeyWindow()
            && window.level() != NSStatusWindowLevel
    };
    if !app.isActive() {
        return;
    }
    let running = |id| NSRunningApplication::runningApplicationWithProcessIdentifier(id);
    let next = from.and_then(running).or_else(|| {
        let stays = app.windows().iter().any(|window| takes_keys(&window));
        let mut others = windows().into_iter().filter(|_| !stays);
        others.find_map(|(owner, _)| running(owner))
    });
    if let Some(next) = next {
        app.yieldActivationToApplication(&next);
        next.activateFromApplication_options(
            &NSRunningApplication::currentApplication(),
            NSApplicationActivationOptions::empty(),
        );
    }
}
