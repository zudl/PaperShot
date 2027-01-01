use std::cell::{Cell, OnceCell, RefCell};
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null_mut};
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSWorkspace;
use objc2_app_kit::{NSAccessibility, NSAttributedStringAttachmentConveniences};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAppearance, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBeep, NSButton, NSEvent, NSEventMask, NSEventModifierFlags,
    NSFont, NSFontAttributeName, NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSMenuItemValidation,
    NSPasteboard, NSStatusBar, NSStatusItem, NSTextAttachment, NSVariableStatusItemLength,
    NSWindow,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSData, NSMutableAttributedString, NSNotification, NSObject,
    NSObjectProtocol, NSRange, NSRect, NSRunLoop, NSString, NSURL, ns_string,
};
use papershot_core::brand::{FOLDER, NAME};
use papershot_core::canvas::{Image, TextMeasure};
use papershot_core::captures::{self, Answer, Busy, Captures, Place, QUIT_TIMEOUT, Question};
use papershot_core::cloud::List;
use papershot_core::document::{cut, whole};
use papershot_core::editor::trim::{Command as TrimCommand, Store, Trim};
use papershot_core::editor::{Command as EditorCommand, Editor, Output};
use papershot_core::event::{Key, Modifiers};
use papershot_core::geometry::PixelRect;
use papershot_core::history::writer::{Opened, changed};
use papershot_core::history::{History, has_captures};
use papershot_core::keymap::{ACTIONS, Action, Binding, DISCARD, MENU, key_label};
use papershot_core::library::{Command as LibraryCommand, Entry, Library};
use papershot_core::overlay::{Command, Drawn, Overlay, escape};
use papershot_core::recorder::{self as lifecycle, Command as RecorderCommand, Job, Plan};
use papershot_core::saved::Wanted;
use papershot_core::settings::Format;
use papershot_core::settings::window::{Account, Command as SettingsCommand};
use papershot_core::surface::{Clip, Surface};
use papershot_core::tools::ToolSettings;
use papershot_core::update::Act;
use papershot_core::upload::server::Server;

use crate::canvas::CoreText;
use crate::capture::writer::{self, System};
use crate::capture::{
    self, Display, Shot, allowed, allowed_or_ask, capture, capture_window, is_shown,
};
use crate::editor;
use crate::host::{self, Claim, Host, REFUSED, front, overlay_window};
use crate::hotkeys::{self, Hotkey};
use crate::library;
use crate::overlay::Selection;
use crate::recorder::{self, Access, Front, Input, Recording, Stage};
use crate::save_panel;
use crate::settings;
use crate::trim;
use crate::update;

/// `kVK_Escape`.
const ESCAPE_KEY: u16 = 53;
/// Of the shortcut that leaves the selection; the others have the index in `ACTIONS`.
const ESCAPE: u32 = u32::MAX;
/// A capture without an answer for this long no longer holds back the next one.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);

struct App {
    mtm: MainThreadMarker,
    status: Retained<NSStatusItem>,
    /// Idle, recording, an update is ready.
    icons: [Retained<NSImage>; 3],
    /// The sizes of the Library; chosen, it opens.
    glance_item: Retained<NSMenuItem>,
    /// Of the captures here and in the cloud.
    marks: [Option<Retained<NSImage>>; 2],
    settings: settings::State,
    history: PathBuf,
    captures: Captures<System>,
    action_items: Vec<(&'static Action, Retained<NSMenuItem>)>,
    discard_item: Retained<NSMenuItem>,
    /// What the recording does; without an action it cannot be chosen.
    note_item: Retained<NSMenuItem>,
    /// Until nothing more is captured.
    recording: Cell<bool>,
    capturing: Cell<Option<Instant>>,
    /// For the selection whose pictures are on their way, by display.
    overlay_windows: RefCell<Vec<(u32, Retained<NSWindow>)>>,
    selection: RefCell<Option<Selection>>,
    /// While there is a selection. Works whichever application has the keyboard.
    escape: RefCell<Option<Hotkey>>,
    stage: RefCell<Option<Stage>>,
    waiting: RefCell<Vec<Box<dyn FnOnce() + Send>>>,
    /// The dialog of Save As… is open.
    asking: Cell<bool>,
    update_item: Retained<NSMenuItem>,
    restarts: Cell<bool>,
}

thread_local! {
    static APP: OnceCell<App> = const { OnceCell::new() };
}

fn with(act: impl FnOnce(&App)) {
    APP.with(|app| {
        if let Some(app) = app.get() {
            act(app);
        }
    });
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShotMenuTarget"]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(run:))]
        fn run(&self, item: &NSMenuItem) {
            let action = item.tag() as u32;
            // An end is of the moment the menu opened, and nothing else has to wait for it.
            let mut ends = false;
            with(|app| {
                ends = app.stops_recording(&ACTIONS[action as usize]);
            });
            if ends {
                pressed(action);
            } else {
                after_menu(action, 40);
            }
        }

        #[unsafe(method(discard:))]
        fn discard(&self, _: &NSMenuItem) {
            with(|app| {
                // Else a second question over the first.
                if !app.asks() {
                    lifecycle::discard(&app.captures);
                }
            });
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _: &NSMenuItem) {
            with(App::open_settings);
        }

        #[unsafe(method(update:))]
        fn update(&self, _: &NSMenuItem) {
            with(App::update);
        }
    }

    unsafe impl NSObjectProtocol for MenuTarget {}

    // Stop is in this menu: open, it is of the recording itself.
    unsafe impl NSMenuDelegate for MenuTarget {
        #[unsafe(method(menuWillOpen:))]
        fn menu_opens(&self, _: &NSMenu) {
            with(|app| {
                app.show_glance();
                app.captures.recording.borrow().hold(true);
            });
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_closed(&self, _: &NSMenu) {
            with(|app| app.captures.recording.borrow().hold(false));
        }
    }

    unsafe impl NSMenuItemValidation for MenuTarget {
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            let mut enabled = true;
            with(|app| {
                let own = app.action_items.iter().find(|(_, own)| &**own == item);
                let sizes = || (&*app.glance_item == item).then(|| &ACTIONS[item.tag() as usize]);
                if let Some(action) = own.map(|(action, _)| *action).or_else(sizes) {
                    let area = app.captures.previous.get().is_some();
                    enabled =
                        app.takes(action) && action.is_enabled(area, || has_captures(&app.history));
                } else if &*app.update_item == item {
                    enabled = app.show_update();
                }
            });
            enabled
        }
    }

    unsafe impl NSApplicationDelegate for MenuTarget {
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _: &NSApplication, _: bool) -> bool {
            front::bring_forward(self.mtm());
            false
        }

        #[unsafe(method(applicationDidBecomeActive:))]
        fn activated(&self, _: &NSNotification) {
            front::activated(self.mtm());
        }

        #[unsafe(method(applicationDidResignActive:))]
        fn deactivated(&self, _: &NSNotification) {
            front::deactivated(self.mtm());
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            let (mut saved, mut restarts) = (true, false);
            with(|app| restarts = app.restarts.take());
            with(|app| saved = app.captures.may_quit() && app.captures.saved_all(QUIT_TIMEOUT));
            if !saved {
                return NSApplicationTerminateReply::TerminateCancel;
            }
            // Behind what the writer has queued here: the clipboard is filled first, and a Save can
            // still ask where to and start its copy.
            DispatchQueue::main().exec_async(move || {
                let mut saved = true;
                with(|app| saved = app.captures.settled(QUIT_TIMEOUT));
                if !saved {
                    with(|app| app.captures.still_saving());
                }
                // Behind the error of that copy.
                DispatchQueue::main().exec_async(move || {
                    let mtm = MainThreadMarker::new().expect("main queue");
                    let saved = saved && (!restarts || restart());
                    NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(saved);
                });
            });
            NSApplicationTerminateReply::TerminateLater
        }
    }
);

/// The folder of the application.
pub fn data() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_default()
        .join("Library/Application Support")
        .join(FOLDER)
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let data = data();
    let new = !data.exists();
    let refused = match own(&data, QUIT_TIMEOUT) {
        Ok(Some(lock)) => {
            // Until the process ends.
            std::mem::forget(lock);
            None
        }
        Ok(None) => Some((
            concat!(env!("APP_NAME"), " is already running."),
            "Another instance is using the same captures and settings. Quit it first.".into(),
        )),
        Err(error) => Some((
            concat!(env!("APP_NAME"), " cannot access its data folder."),
            format!("{}\n{error}", data.display()),
        )),
    };
    if let Some((what, why)) = refused {
        front::activate(&app);
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(what));
        alert.setInformativeText(&NSString::from_str(&why));
        alert.runModal();
        return;
    }
    let history = data.join("history");
    let settings = settings::State::load(
        data.join(papershot_core::settings::FILE),
        Default::default(),
    );
    settings.started(new);
    let retention_days = settings.retention_days();

    let target: Retained<MenuTarget> = unsafe { msg_send![MenuTarget::alloc(mtm), init] };
    let menu = NSMenu::new(mtm);
    hotkeys::listen(shortcut);
    settings.register();
    let mut action_items = Vec::new();
    for group in MENU {
        for id in group {
            let item = add_item(&menu, ns_string!(""), sel!(run:), ns_string!(""));
            unsafe { item.setTarget(Some(&target)) };
            let index = ACTIONS.iter().position(|action| action.id == *id);
            let index = index.expect("an action");
            item.setTag(index as isize);
            action_items.push((&ACTIONS[index], item));
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    let discard_item = unsafe {
        menu.insertItemWithTitle_action_keyEquivalent_atIndex(
            &NSString::from_str(DISCARD),
            Some(sel!(discard:)),
            ns_string!(""),
            MENU[0].len() as isize,
        )
    };
    unsafe { discard_item.setTarget(Some(&target)) };
    let note_item = unsafe {
        menu.insertItemWithTitle_action_keyEquivalent_atIndex(
            ns_string!(""),
            None,
            ns_string!(""),
            0,
        )
    };
    let glance_item = unsafe {
        menu.insertItemWithTitle_action_keyEquivalent_atIndex(
            ns_string!(""),
            Some(sel!(run:)),
            ns_string!(""),
            0,
        )
    };
    unsafe { glance_item.setTarget(Some(&target)) };
    let library = ACTIONS
        .iter()
        .position(|action| action.id == "library.open");
    glance_item.setTag(library.expect("an action") as isize);
    menu.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), 1);
    let update_item = add_item(&menu, ns_string!(""), sel!(update:), ns_string!(""));
    unsafe { update_item.setTarget(Some(&target)) };
    update_item.setHidden(true);
    let settings_item = add_item(
        &menu,
        ns_string!("Settings…"),
        sel!(openSettings:),
        ns_string!(","),
    );
    unsafe { settings_item.setTarget(Some(&target)) };
    add_item(&menu, ns_string!("Quit"), sel!(terminate:), ns_string!("q"));

    app.setMainMenu(Some(&main_menu(mtm, &target)));

    let status = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    status.setMenu(Some(&menu));
    let writer = writer::start(history.clone(), retention_days);
    let (server, ways) = (settings.server(), settings.ways.clone());
    let state = App {
        mtm,
        status,
        icons: status_icons(),
        glance_item,
        marks: [ns_string!("desktopcomputer"), ns_string!("cloud")]
            .map(|mark| NSImage::imageWithSystemSymbolName_accessibilityDescription(mark, None)),
        settings,
        captures: Captures::new(System, writer, &server, ways),
        history,
        action_items,
        discard_item,
        note_item,
        recording: Cell::default(),
        capturing: Cell::default(),
        overlay_windows: RefCell::default(),
        selection: RefCell::default(),
        escape: RefCell::default(),
        stage: RefCell::default(),
        waiting: RefCell::default(),
        asking: Cell::default(),
        update_item,
        restarts: Cell::default(),
    };
    state.show_status("");
    state.refresh_menu();
    APP.with(|app| app.set(state).ok().expect("one run"));
    app.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    with(|app| {
        app.captures.refresh_account();
        app.settings
            .updates
            .watch::<update::System>(&data, System, &app.settings.ways, |news| {
                with(|app| {
                    app.settings.update_heard(news);
                    app.show_update();
                });
            });
    });

    if allowed() {
        // The first capture of a process is three times slower than the next ones.
        capture(Display::all(mtm), |_| {});
    }
    app.run();
}

/// Holds the folder for this process. Two that write one history lose captures, and the system knows
/// only copies with the same id as the same application. `None`: another one has it, also after
/// `patience`: one that quits still saves.
fn own(folder: &Path, patience: Duration) -> io::Result<Option<File>> {
    std::fs::create_dir_all(folder)?;
    let file = File::create(folder.join("lock"))?;
    let end = Instant::now() + patience;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if Instant::now() >= end => return Ok(None),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

fn handler(action: &Action) -> Option<fn(&App)> {
    Some(match action.id {
        "capture.area.copy" => App::select,
        "capture.area.link" => App::select_link,
        "capture.area.annotate" => App::annotate,
        "capture.screen.copy" => App::take_screen,
        "capture.previous.copy" => |app| app.take_previous(Output::Copy),
        "editor.openLatest" => |app| app.captures.open_editor(None),
        "library.open" => |app| app.captures.open_library(),
        "record.toggle" => App::toggle_recording,
        _ => return None,
    })
}

pub fn activity() {
    with(|app| app.settings.refresh_update());
}

pub fn busy() -> Option<Busy> {
    let mut busy = None;
    with(|app| busy = app.busy());
    busy
}

pub fn settings_command(command: SettingsCommand) {
    with(|app| {
        if app.captures.account(&command) {
            return;
        }
        let days = app.settings.retention_days();
        let refresh = matches!(
            command,
            SettingsCommand::Listening(false)
                | SettingsCommand::Rebind(..)
                | SettingsCommand::Reset(_)
                | SettingsCommand::ResetAll
                | SettingsCommand::ResetSettings
        );
        let recording = matches!(command, SettingsCommand::Recording(_));
        match command {
            SettingsCommand::Update(Act::Restart) => app.update(),
            SettingsCommand::Update(Act::Show) => {
                if let Some(ready) = app.settings.updates.ready() {
                    ready.show::<update::System>(&System);
                }
            }
            _ => {}
        }
        app.settings.apply(command);
        if recording {
            app.check_microphone();
        }
        let next = app.settings.retention_days();
        if days != next {
            app.captures.retain(next);
        }
        if refresh {
            app.refresh_menu();
            app.captures.rebind(&app.settings.keymap());
        }
    });
}

pub fn settings_closed() {
    with(|app| {
        settings::close(&app.settings);
        app.give_way(Front::Settings, false);
        app.captures.account(&SettingsCommand::CancelConnect);
    });
}

fn shortcut(id: u32) {
    if !hotkeys::tracking_menu() {
        return pressed(id);
    }
    if id == ESCAPE {
        return hotkeys::dismiss_menu();
    }
    with(|app| {
        let Some(action) = ACTIONS.get(id as usize).filter(|action| app.takes(action)) else {
            return;
        };
        if app.stops_recording(action) {
            pressed(id);
            hotkeys::dismiss_menu();
        } else if app.freezes_screen(action) && allowed() {
            pressed(id);
        } else {
            hotkeys::dismiss_menu();
            soon(move || after_menu(id, 40));
        }
    });
}

fn pressed(id: u32) {
    with(|app| {
        if id == ESCAPE {
            match app.annotated() {
                Some(host) => escape(&host, &CoreText),
                None => app.cancel(),
            }
        } else if let Some(action) = ACTIONS.get(id as usize)
            && app.takes(action)
            && let Some(act) = handler(action)
        {
            act(app);
        }
    });
}

impl lifecycle::Shell for System {
    type Running = Recording;

    fn with_flow(act: impl FnOnce(&mut lifecycle::Flow<Self>)) {
        with(|app| act(&mut app.captures.recording.borrow_mut()));
    }

    fn claim_later(&self) -> Claim {
        Claim::later()
    }

    fn end(&self, recording: &Recording, keep: bool) {
        recording.end(keep);
        with(|app| app.show_recording(false));
    }

    fn count(&self, recording: &Recording) {
        recording.count(|| with(|app| app.captures.recording.borrow().tick()));
    }

    fn show(&self, recording: &Recording, elapsed: Duration) {
        recording.bar().update(|bar| bar.tick(elapsed));
    }

    fn hold(&self, recording: &Recording, on: bool) {
        recording.hold(on);
    }

    fn status(&self, note: &str) {
        with(|app| app.show_status(note));
    }

    fn beep(&self) {
        NSBeep();
    }
}

/// `false`: this process goes on.
fn restart() -> bool {
    let mut result = Ok(());
    with(|app| {
        if let Some(ready) = app.settings.updates.ready() {
            result = ready.restart::<update::System>();
        }
    });
    result
        .map_err(|error| fail("Could not start the update.", error.to_string()))
        .is_ok()
}

impl App {
    fn stops_recording(&self, action: &Action) -> bool {
        action.id == "record.toggle" && self.captures.recording.borrow().running().is_some()
    }

    /// What would come over the dialog of Save As… waits for the person; a recording ends.
    fn takes(&self, action: &Action) -> bool {
        !self.asking.get() || self.stops_recording(action)
    }

    fn busy(&self) -> Option<Busy> {
        let choosing = self.selection.borrow().is_some() || self.stage.borrow().is_some();
        self.captures.busy(choosing, self.settings.unconfirmed())
    }

    fn show_update(&self) -> bool {
        let line = self.settings.updates.line(self.busy());
        self.update_item.setHidden(line.is_none());
        let (title, enabled) = line.unwrap_or_default();
        self.update_item.setTitle(&NSString::from_str(&title));
        self.show_icon();
        enabled
    }

    fn show_glance(&self) {
        let (sizes, said) = self.captures.glance().unwrap_or_default();
        let line = self
            .status
            .menu(self.mtm)
            .and_then(|menu| menu.itemAtIndex(1));
        for item in [Some(self.glance_item.clone()), line].into_iter().flatten() {
            item.setHidden(sizes.is_empty());
        }
        let text = NSMutableAttributedString::new();
        for (mark, size) in self.marks.iter().zip(sizes) {
            let picture = NSTextAttachment::new();
            picture.setImage(mark.as_deref());
            let picture = NSAttributedString::attributedStringWithAttachment(&picture);
            text.appendAttributedString(&picture);
            let size = NSString::from_str(&format!(" {size}   "));
            text.appendAttributedString(&NSAttributedString::from_nsstring(&size));
        }
        let all = NSRange::new(0, text.length());
        unsafe {
            text.addAttribute_value_range(NSFontAttributeName, &NSFont::menuFontOfSize(0.0), all)
        };
        let said = NSString::from_str(&said);
        self.glance_item.setAttributedTitle(Some(&text));
        // The pictures have no words.
        self.glance_item.setAccessibilityTitle(Some(&said));
        self.glance_item.setToolTip(Some(&said));
    }

    fn update(&self) {
        let Some(ready) = self.settings.updates.ready() else {
            return;
        };
        if !ready.replaces() {
            ready.offer::<update::System>(&System);
        } else if self.show_update() {
            self.restarts.set(true);
            NSApplication::sharedApplication(self.mtm).terminate(None);
        }
    }

    fn show_recording(&self, recording: bool) {
        self.recording.set(recording);
        self.refresh_menu();
    }

    fn refresh_menu(&self) {
        let recording = self.recording.get();
        self.discard_item.setHidden(!recording);
        let keymap = self.settings.keymap();
        for (action, item) in &self.action_items {
            let title = action.menu_title(recording, self.settings.taken(action));
            item.setTitle(&NSString::from_str(&title));
            item.setKeyEquivalent(ns_string!(""));
            if let Some(&binding) = keymap.bindings(action).first() {
                show_shortcut(item, binding);
            }
        }
    }

    fn show_status(&self, note: &str) {
        // Not beside the icon: a full menu bar drops an item that grows, and Discard with it.
        let title = match self.recording.get() {
            true => format!("Recording, {note}"),
            false => "Saving…".into(),
        };
        self.note_item.setTitle(&NSString::from_str(&title));
        self.note_item.setHidden(note.is_empty());
        self.show_icon();
    }

    fn show_icon(&self) {
        let busy = !self.note_item.isHidden();
        let icon = match self.update_item.isHidden() {
            _ if busy => &self.icons[1],
            true => &self.icons[0],
            false => &self.icons[2],
        };
        if let Some(button) = self.status.button(self.mtm)
            && button.image().as_ref() != Some(icon)
        {
            button.setImage(Some(icon));
        }
    }

    fn asks(&self) -> bool {
        let app = NSApplication::sharedApplication(self.mtm);
        app.modalWindow().is_some()
    }

    fn ready_to_capture(&self) -> bool {
        let busy = |since: Instant| since.elapsed() < CAPTURE_TIMEOUT;
        !self.asks() && !self.capturing.get().is_some_and(busy)
    }

    fn may_capture(&self) -> bool {
        self.ready_to_capture() && allowed_or_ask(self.mtm)
    }

    fn freezes_screen(&self, action: &Action) -> bool {
        self.ready_to_capture()
            && self.selection.borrow().is_none()
            && (action.group == "Capture"
                || (action.id == "record.toggle"
                    && self.stage.borrow().is_none()
                    && !self.captures.recording.borrow().is_active()))
    }

    fn capture(&self, displays: Vec<Display>, then: impl FnOnce(&App, Vec<Shot>) + Send + 'static) {
        let started = Instant::now();
        self.capturing.set(Some(started));
        self.overlay_windows.take();
        let tracking = hotkeys::tracking_menu();
        let finish = move |result| {
            with(|app| {
                if app.capturing.get() != Some(started) {
                    return;
                }
                app.capturing.set(None);
                match result {
                    Ok(shots) => then(app, shots),
                    Err(error) => {
                        app.overlay_windows.take();
                        fail(
                            "Could not capture the screen.",
                            format!(
                                "{error}\nIf you just granted permission, quit and reopen {NAME}."
                            ),
                        );
                    }
                }
            });
        };
        capture(displays, move |result| {
            if tracking {
                with(|app| {
                    if app.capturing.get() == Some(started) {
                        hotkeys::dismiss_menu();
                    }
                });
            }
            DispatchQueue::main().exec_async(move || finish(result));
        });
    }

    fn select(&self) {
        self.open_selection(None, false, false);
    }

    fn select_link(&self) {
        self.open_selection(None, false, true);
    }

    fn annotate(&self) {
        self.open_selection(Some(self.settings.tools()), false, false);
    }

    fn open_selection(&self, annotate: Option<ToolSettings>, record: bool, link: bool) {
        if let Some(selection) = self.selection.borrow().as_ref() {
            selection.overlays.links.set(link);
            selection.overlays.switch(annotate.as_ref());
            selection.overlays.record(record);
            return;
        }
        if !self.may_capture() {
            return;
        }
        self.cancel();
        let displays = Display::all(self.mtm);
        self.capture(displays.clone(), move |app, shots| {
            let windows = app.overlay_windows.take();
            // It came up meanwhile, and the overlay would cover it.
            if app.asks() {
                return;
            }
            app.hold_escape();
            let keymap = app.settings.keymap();
            let selection =
                Selection::open(app.mtm, shots, windows, &keymap, annotate, chosen, || {
                    with(App::cancel);
                });
            selection.overlays.links.set(link);
            selection.overlays.in_points(app.settings.in_points());
            selection.overlays.record(record);
            app.selection.replace(Some(selection));
            changed(&System);
        });
        // While the system takes the pictures there is nothing else to do.
        let window = |display: Display| (display.id, overlay_window(self.mtm, display.frame));
        let windows = displays.into_iter().map(window).collect();
        self.overlay_windows.replace(windows);
    }

    fn take_screen(&self) {
        // The frame has none of the annotations, a redaction neither.
        if self.annotated().is_some() {
            return NSBeep();
        }
        let Some(display) = Display::current(self.mtm) else {
            return;
        };
        if let Some((display, frame)) = self.frozen(display.id) {
            let area = whole(frame.size);
            return self.keep(display, frame, area, Drawn::default(), Output::Copy);
        }
        if self.may_capture() {
            self.cancel();
            self.capture(vec![display], |app, shots| {
                for shot in shots {
                    let area = whole(shot.image.size);
                    app.keep(
                        shot.display,
                        shot.image,
                        area,
                        Drawn::default(),
                        Output::Copy,
                    );
                }
            });
        }
    }

    fn take_previous(&self, output: Output) {
        let known = self.captures.previous.get().and_then(|(known, area)| {
            let display = Display::all(self.mtm)
                .into_iter()
                .find(|display| display.id == known.id)?;
            Some((display, area))
        });
        let Some((display, area)) = known else {
            return NSBeep();
        };
        if let Some(selection) = self.selection.borrow().as_ref()
            && selection.overlays.annotates()
        {
            if let Some(overlay) = selection.overlays.get(display.id) {
                overlay.update(|overlay| overlay.annotate(area, &CoreText));
            }
            return;
        }
        if self.chooses_recording() {
            self.open_stage(display, area);
        } else if let Some((display, frame)) = self.frozen(display.id) {
            self.keep(display, frame, area, Drawn::default(), output);
        } else if self.may_capture() {
            self.cancel();
            self.take_live(display, area, output);
        }
    }

    fn annotated(&self) -> Option<Host<Overlay>> {
        self.selection.borrow().as_ref()?.overlays.annotated()
    }

    fn frozen(&self, id: u32) -> Option<(Display, Image)> {
        self.selection.borrow().as_ref()?.frame(id)
    }

    fn take_live(&self, display: Display, area: PixelRect, output: Output) {
        self.capture(vec![display], move |app, shots| {
            for shot in shots {
                app.keep(shot.display, shot.image, area, Drawn::default(), output);
            }
        });
    }

    fn take_window(
        &self,
        display: Display,
        frame: Image,
        area: PixelRect,
        id: usize,
        output: Output,
    ) {
        let claim = Claim::new();
        self.captures.previous.set(Some((display, area)));
        // The picture of the display goes with its window.
        let (frame, area) = (cut(&frame, area), whole(area.size()));
        self.cancel();
        let started = Instant::now();
        self.capturing.set(Some(started));
        capture_window(id as u32, Display::all(self.mtm), move |image| {
            with(|app| {
                if app.capturing.get() != Some(started) {
                    return;
                }
                app.capturing.set(None);
                let (picture, scale, area) = image.unwrap_or((frame, display.scale, area));
                app.captures
                    .keep_window(display, picture, scale, area, output, claim);
            });
        });
    }

    fn keep(&self, display: Display, frame: Image, area: PixelRect, drawn: Drawn, output: Output) {
        let scale = display.scale;
        self.captures
            .keep(display, frame, scale, area, drawn, output);
    }

    fn store_trim(&self, recording: &trim::Opened, store: Store) {
        let id = recording.item.meta.created_at;
        let writer = self.captures.writer.clone();
        self.captures.trim(id, &store.clone(), |stored| {
            self.captures.exports.write(
                System,
                writer,
                recording,
                store,
                |from, to, range, samples, stop| {
                    autoreleasepool(|_| trim::video::trim(from, to, range, samples, stop))
                },
                stored,
            );
        });
    }

    fn toggle_recording(&self) {
        if self.captures.recording.borrow_mut().toggle() {
            return;
        }
        if self.stage.borrow().is_some() {
            return self.record();
        }
        if self.chooses_recording() {
            return self.cancel();
        }
        if self.annotated().is_some() {
            return NSBeep();
        }
        self.open_selection(None, true, false);
    }

    fn chooses_recording(&self) -> bool {
        let selection = self.selection.borrow();
        selection
            .as_ref()
            .is_some_and(|open| open.overlays.records())
    }

    fn open_stage(&self, display: Display, area: PixelRect) {
        self.cancel();
        let area = self.captures.recording.borrow().area(area, display.size());
        if let Some(area) = area {
            if area != whole(display.size()) {
                self.captures.previous.set(Some((display, area)));
            }
            let stage = Stage::open(self.mtm, display, area, recorder_command);
            self.stage.replace(Some(stage));
            changed(&System);
        }
    }

    fn open_settings(&self) {
        if !self.give_way(Front::Settings, true) {
            self.cancel();
        }
        settings::show(&self.settings, self.mtm);
    }

    /// `false`: there is no area.
    fn give_way(&self, front: Front, there: bool) -> bool {
        let stage = self.stage.borrow();
        let Some(stage) = stage.as_ref() else {
            return false;
        };
        // They open again with the settings of then.
        if there && stage.has_options() {
            let settings = || self.settings.recording();
            stage.apply(self.mtm, &RecorderCommand::Options, settings);
        }
        stage.give_way(front, there);
        true
    }

    fn record(&self) {
        if self.settings.recording().format == Format::Mp4 && !self.check_microphone() {
            return;
        }
        let Some(stage) = self.stage.take() else {
            return;
        };
        let (display, area) = (stage.display, stage.area());
        let leaving = stage.windows();
        drop(stage);
        self.cancel();
        // Unplugged or resized since.
        if !Display::all(self.mtm).contains(&display) {
            return fail(
                "Could not record the screen.",
                "The display has changed. Choose the area again.".into(),
            );
        }
        let recording = &self.captures.recording;
        let Some(area) = recording.borrow().area(area, display.size()) else {
            return;
        };
        if area != whole(display.size()) {
            self.captures.previous.set(Some((display, area)));
        }
        let settings = self.settings.recording();
        let plan = Plan::new(area, display.scale, &settings);
        let (history, orders) = (self.history.clone(), self.captures.writer.clone());
        let stored = Box::new(|item, file, shown| {
            with(|app| app.captures.recorded(item, file, shown));
        });
        let (job, link) = Job::new(System, history, orders, settings.format, stored);
        let input = Input {
            display,
            plan,
            settings: settings.clone(),
            leaving,
        };
        let running = Recording::start(self.mtm, input, job, recorder_command);
        recording.borrow_mut().begin(running, link, &settings);
        self.show_recording(true);
    }

    /// `false`: a microphone is chosen and not allowed; the user is asked or told.
    fn check_microphone(&self) -> bool {
        if self.settings.recording().microphone.is_none() {
            return true;
        }
        let access = recorder::microphone_access();
        if access == Access::Allowed {
            return true;
        }
        // It would cover the question.
        self.give_way(Front::Question, true);
        if access == Access::Unasked {
            recorder::ask_for_microphone(|allowed| {
                with(|app| {
                    if allowed {
                        app.give_way(Front::Question, false);
                    } else {
                        app.refuse_microphone();
                    }
                });
            });
        } else {
            self.refuse_microphone();
        }
        false
    }

    fn refuse_microphone(&self) {
        let mut recording = self.settings.recording();
        recording.microphone = None;
        match self.settings.set_recording(recording) {
            Ok(()) => {
                let asked = captures::Shell::ask(
                    &System,
                    &Question {
                        title: "The microphone is off.".into(),
                        details: format!(
                            "Allow {NAME} to use the microphone, then turn it on again."
                        ),
                        act: "Open System Settings",
                        more: None,
                        leave: "Close",
                        careful: false,
                    },
                );
                if asked {
                    capture::open_privacy(ns_string!("Privacy_Microphone"));
                }
            }
            Err(error) => fail("Could not turn the microphone off.", error),
        }
        // Behind that dialog.
        DispatchQueue::main().exec_async(|| {
            with(|app| {
                app.give_way(Front::Question, false);
            });
        });
    }

    fn hold_escape(&self) {
        let binding = Binding {
            key: Key::Escape,
            modifiers: Modifiers::default(),
        };
        self.escape.replace(Hotkey::register(ESCAPE, binding));
    }

    fn cancel(&self) {
        self.escape.take();
        // Its windows come back here when they close.
        let stage = self.stage.take();
        drop(stage);
        // Closing the overlays comes back here: the cells must not be borrowed.
        let selection = self.selection.take();
        drop(selection);
        changed(&System);
        for dialog in self.waiting.take() {
            soon(move || present(dialog));
        }
    }
}

/// The menu fades, and would be in the picture. `tries`: frames to wait for it.
fn after_menu(action: u32, tries: u32) {
    let pictured = matches!(ACTIONS[action as usize].group, "Capture" | "Recording");
    if !hotkeys::tracking_menu() && (!pictured || tries == 0 || !is_shown(&[])) {
        return pressed(action);
    }
    if tries == 0 {
        return;
    }
    let when = DispatchTime::try_from(Duration::from_millis(16)).expect("a short time");
    let _ = DispatchQueue::main().after(when, move || after_menu(action, tries - 1));
}

impl captures::Shell for System {
    type Host<T: Surface + 'static> = Host<T>;
    type Display = Display;

    fn with(act: impl FnOnce(&Captures<Self>)) {
        with(|app| act(&app.captures));
    }

    fn text(&self) -> Option<Rc<dyn TextMeasure>> {
        Some(Rc::new(CoreText))
    }

    fn display(&self) -> Option<Display> {
        Display::current(MainThreadMarker::new()?)
    }

    fn open_editor(
        &self,
        display: Option<Display>,
        opened: Opened,
        command: impl Fn(&Host<Editor>, EditorCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Editor>> {
        let mut editor = None;
        with(|app| {
            let (keys, tools) = (app.settings.keymap(), app.settings.tools());
            editor = Some(editor::open(
                app.mtm, display, opened, keys, tools, command, closed,
            ));
        });
        editor
    }

    fn open_trim(
        &self,
        display: Option<Display>,
        opened: trim::Opened,
        command: impl Fn(&Host<Trim>, TrimCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Trim>> {
        let mut window = None;
        with(|app| {
            let store = |recording: &trim::Opened, store| {
                with(|app| app.store_trim(recording, store));
            };
            let keys = app.settings.keymap();
            window = trim::open(app.mtm, display, opened, keys, store, command, closed)
                .inspect_err(|error| fail("Could not open the recording.", error.to_string()))
                .ok();
        });
        window
    }

    fn change(&self) -> isize {
        NSPasteboard::generalPasteboard().changeCount()
    }

    fn claim(&self) -> Option<Claim> {
        Some(Claim::new())
    }

    fn claimed(&self, claim: &Claim) -> Option<isize> {
        Some(claim.change)
    }

    fn claim_at(&self, change: isize) -> Claim {
        Claim::at(&NSPasteboard::generalPasteboard(), change)
    }

    fn copy_file(&self, claim: Claim, file: PathBuf) -> Result<Option<isize>, String> {
        claim.files_change(&[file]).map_err(|()| REFUSED.into())
    }

    fn replace(&self, change: isize, clip: Clip) -> Result<Option<isize>, String> {
        host::replace(&NSPasteboard::generalPasteboard(), change, &clip)
    }

    fn clear(&self, change: isize) -> Option<isize> {
        host::clear(&NSPasteboard::generalPasteboard(), change)
    }

    fn reveal(&self, files: Vec<PathBuf>) {
        // Known as files: else the disk is asked for each.
        let url = |file: &PathBuf| {
            NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&file.to_string_lossy()), false)
        };
        let files: Vec<_> = files.iter().map(url).collect();
        NSWorkspace::sharedWorkspace()
            .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&files));
    }

    fn ask_where(&self, _: Option<&Place<Self>>, wanted: &Wanted) -> Option<PathBuf> {
        let mtm = MainThreadMarker::new()?;
        front::activate(&NSApplication::sharedApplication(mtm));
        with(|app| app.asking.set(true));
        let chosen = save_panel::ask(mtm, wanted);
        with(|app| app.asking.set(false));
        chosen
    }

    fn show_general(&self) {
        with(|app| {
            app.give_way(Front::Settings, true);
            settings::show_general(&app.settings, app.mtm);
        });
    }

    fn cancel(&self) {
        with(App::cancel);
    }

    fn nothing(&self, _: &str) {
        NSBeep();
    }

    fn remember(&self, tools: [ToolSettings; 2]) {
        with(|app| app.settings.remember(&tools));
    }

    fn step_aside(&self, place: &Place<Self>) {
        match place {
            Place::Editor(editor) => editor.step_aside(),
            Place::Trim(trim) => trim.step_aside(),
        }
    }

    fn present(&self, dialog: impl FnOnce(&Captures<Self>) + Send + 'static) {
        soon(|| present(|| <Self as captures::Shell>::with(dialog)));
    }

    fn choose(&self, question: &Question) -> Answer {
        let mtm = MainThreadMarker::new().expect("main thread");
        front::activate(&NSApplication::sharedApplication(mtm));
        let (alert, answers, leave) = alert(mtm, question);
        // A button has one key: here Return and Esc both leave.
        let keys = question.careful.then(|| {
            leave.setKeyEquivalent(ns_string!("\r"));
            let leave = leave.clone();
            let pressed = RcBlock::new(move |event: NonNull<NSEvent>| {
                if unsafe { event.as_ref() }.keyCode() == ESCAPE_KEY {
                    unsafe { leave.performClick(None) };
                    return null_mut();
                }
                event.as_ptr()
            });
            let mask = NSEventMask::KeyDown;
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &pressed) }
        });
        if !question.careful {
            leave.setKeyEquivalent(ns_string!("\u{1b}"));
        }
        let pressed = alert.runModal() - NSAlertFirstButtonReturn;
        if let Some(monitor) = keys.flatten() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        let pressed = usize::try_from(pressed).ok();
        let answer = pressed.and_then(|at| answers.get(at));
        answer.copied().unwrap_or(Answer::Leave)
    }

    fn account(&self, account: Account, note: String) {
        with(|app| app.settings.set_account(account, note));
    }

    fn show_account(&self) {
        with(|app| {
            app.give_way(Front::Settings, true);
            settings::show_account(&app.settings, app.mtm);
        });
    }

    fn show_server(&self) {
        with(|app| {
            app.give_way(Front::Settings, true);
            settings::show_server(&app.settings, app.mtm);
        });
    }

    fn set_server(&self, server: Option<Server>) -> Result<(), String> {
        let mut result = Ok(());
        with(|app| result = app.settings.set_server(server));
        result
    }

    fn server_checked(&self, result: Option<Result<(), String>>) {
        with(|app| app.settings.server_checked(result));
    }

    fn in_points(&self) -> bool {
        let mut on = false;
        with(|app| on = app.settings.in_points());
        on
    }

    fn expiry_days(&self) -> Option<u16> {
        let mut days = None;
        with(|app| days = app.settings.upload_expiry_days());
        days
    }

    fn open_library(
        &self,
        command: impl Fn(LibraryCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Library>> {
        let mut window = None;
        with(|app| {
            let keys = app.settings.keymap();
            window = Some(library::open(app.mtm, keys, command, closed));
        });
        window
    }

    fn entries(history: &History, list: &List) -> Vec<Entry> {
        library::entries(history, list)
    }
    fn day(at: u64) -> String {
        library::day(at)
    }
}

fn chosen(display: Display, command: Command) {
    with(|app| {
        let selection = app.selection.borrow();
        let output = selection.as_ref().map(|open| open.overlays.output());
        drop(selection);
        let capture_output = output.unwrap_or(Output::Copy);
        match command {
            Command::Commit { area, .. } if app.chooses_recording() => {
                app.open_stage(display, area);
            }
            Command::Commit {
                area,
                window: Some(id),
            } => {
                if let Some((display, frame)) = app.frozen(display.id) {
                    app.take_window(display, frame, area, id, capture_output);
                }
            }
            Command::Commit { area, .. } => {
                if let Some((display, frame)) = app.frozen(display.id) {
                    app.keep(display, frame, area, Drawn::default(), capture_output);
                }
            }
            Command::PreviousArea => app.take_previous(capture_output),
            Command::Annotating => {
                if let Some(selection) = app.selection.borrow().as_ref() {
                    selection.overlays.rest(display.id);
                }
            }
            Command::Finish {
                area,
                drawn,
                output,
            } => {
                if let Some((display, frame)) = app.frozen(display.id) {
                    app.keep(display, frame, area, drawn, output);
                }
            }
            Command::Remember(tools) => app.settings.remember(&tools),
            Command::TakeKeyboard | Command::MovePointer(_) => {}
        }
    });
}

fn recorder_command(command: RecorderCommand) {
    with(|app| match command {
        RecorderCommand::Change(recording) => match app.settings.set_recording(recording) {
            Ok(()) => {
                app.check_microphone();
            }
            Err(error) => {
                // The options show what is not stored: nothing may be recorded with it.
                app.cancel();
                fail("Could not change the recording.", error);
            }
        },
        RecorderCommand::OpenSettings => app.open_settings(),
        RecorderCommand::Record => app.record(),
        RecorderCommand::Close => app.cancel(),
        RecorderCommand::Stop => app.captures.recording.borrow_mut().stop(),
        RecorderCommand::Hold(on) => app.captures.recording.borrow().hold(on),
        asked => {
            if let Some(stage) = app.stage.borrow().as_ref() {
                stage.apply(app.mtm, &asked, || app.settings.recording());
            }
        }
    });
}

/// For a menu over a selection: the system would keep `Esc` for its shortcut until the menu has
/// closed, and then end the selection with everything drawn in it.
pub fn without_escape(menu: impl FnOnce()) {
    let mut held = false;
    with(|app| held = app.escape.take().is_some());
    menu();
    with(|app| {
        if held && app.selection.borrow().is_some() {
            app.hold_escape();
        }
    });
}

/// With what its buttons answer, and the one that leaves.
fn alert(
    mtm: MainThreadMarker,
    question: &Question,
) -> (Retained<NSAlert>, Vec<Answer>, Retained<NSButton>) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&question.title));
    alert.setInformativeText(&NSString::from_str(&question.details));
    let add = |label| alert.addButtonWithTitle(&NSString::from_str(label));
    if let Some(more) = question.more {
        // One above the other, where Cancel is the last.
        add(question.act).setKeyEquivalent(ns_string!(""));
        add(more).setHasDestructiveAction(true);
        let leave = add(question.leave);
        return (alert, vec![Answer::Act, Answer::More, Answer::Leave], leave);
    }
    if question.careful {
        let leave = add(question.leave);
        add(question.act);
        return (alert, vec![Answer::Leave, Answer::Act], leave);
    }
    add(question.act);
    let leave = add(question.leave);
    (alert, vec![Answer::Act, Answer::Leave], leave)
}

/// Runs a dialog now, or after the selection: under its windows nobody could reach it.
/// Not as a block of the main queue: until its dialog is answered that would run no other one, and the
/// panels of the system need it themselves.
fn soon(act: impl FnOnce() + Send + 'static) {
    let act = Cell::new(Some(act));
    let block = RcBlock::new(move || {
        if let Some(act) = act.take() {
            act();
        }
    });
    unsafe { NSRunLoop::mainRunLoop().performBlock(&block) };
}

fn present(dialog: impl FnOnce() + Send + 'static) {
    let mut dialog = Some(dialog);
    with(|app| {
        let visible = app.stage.borrow().as_ref().is_some_and(Stage::is_visible);
        if (app.selection.borrow().is_some() || visible)
            && let Some(dialog) = dialog.take()
        {
            app.waiting.borrow_mut().push(Box::new(dialog));
        }
    });
    if let Some(dialog) = dialog {
        dialog();
    }
}

/// On the main thread, before the answer to the order that wanted the copy.
pub fn copy_refused() {
    with(|app| app.captures.copy_refused(REFUSED.into()));
}

/// From any thread.
pub fn fail(what: &'static str, why: String) {
    let alert = move || {
        let mtm = MainThreadMarker::new().expect("main queue");
        front::activate(&NSApplication::sharedApplication(mtm));
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(what));
        alert.setInformativeText(&NSString::from_str(&why));
        alert.runModal();
    };
    DispatchQueue::main().exec_async(move || present(alert));
}

fn image(svg: &str) -> Retained<NSImage> {
    NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(svg.as_bytes())).expect("SVG")
}

/// The recording and update icons cannot be templates because their marks keep a colour.
fn status_icons() -> [Retained<NSImage>; 3] {
    const MARK: &str = include_str!("../../assets/menubar.svg");
    const RECORDING: &str = include_str!("../../assets/menubar-recording.svg");
    const UPDATE: &str = include_str!("../../assets/menubar-update.svg");
    let idle = image(MARK);
    idle.setTemplate(true);
    let coloured = |svg: &str| {
        let light = image(svg);
        let dark = image(&svg.replace("stroke=\"#000\"", "stroke=\"#fff\""));
        let paint = RcBlock::new(move |bounds: NSRect| {
            // Of the bar: it follows the wallpaper, not the system.
            let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
            let name = NSAppearance::currentDrawingAppearance()
                .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names));
            let is_dark = name.is_some_and(|name| &*name == names[1]);
            if is_dark { &dark } else { &light }.drawInRect(bounds);
            true.into()
        });
        NSImage::imageWithSize_flipped_drawingHandler(idle.size(), false, &paint)
    };
    let (recording, update) = (coloured(RECORDING), coloured(UPDATE));
    for icon in [&idle, &recording] {
        icon.setAccessibilityDescription(Some(ns_string!(env!("APP_NAME"))));
    }
    let ready = ns_string!(concat!(env!("APP_NAME"), ", update ready"));
    update.setAccessibilityDescription(Some(ready));
    [idle, recording, update]
}

fn main_menu(mtm: MainThreadMarker, target: &MenuTarget) -> Retained<NSMenu> {
    let menu = |title: &NSString, items: &[(&NSString, Sel, &NSString)]| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), title);
        for (title, action, key) in items {
            if title.is_empty() {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            } else {
                add_item(&menu, title, *action, key);
            }
        }
        menu
    };
    let line = (ns_string!(""), sel!(run:), ns_string!(""));
    let own = menu(
        ns_string!(env!("APP_NAME")),
        &[
            (
                ns_string!("Settings…"),
                sel!(openSettings:),
                ns_string!(","),
            ),
            line,
            (
                ns_string!(concat!("Hide ", env!("APP_NAME"))),
                sel!(hide:),
                ns_string!("h"),
            ),
            (
                ns_string!("Show All"),
                sel!(unhideAllApplications:),
                ns_string!(""),
            ),
            line,
            (ns_string!("Quit"), sel!(terminate:), ns_string!("q")),
        ],
    );
    if let Some(settings) = own.itemAtIndex(0) {
        unsafe { settings.setTarget(Some(target)) };
    }
    let file = menu(
        ns_string!("File"),
        &[(ns_string!("Close"), sel!(performClose:), ns_string!("w"))],
    );
    let edit = menu(
        ns_string!("Edit"),
        &[
            (ns_string!("Undo"), sel!(undo:), ns_string!("z")),
            (ns_string!("Redo"), sel!(redo:), ns_string!("Z")),
            line,
            (ns_string!("Cut"), sel!(cut:), ns_string!("x")),
            (ns_string!("Copy"), sel!(copy:), ns_string!("c")),
            (ns_string!("Paste"), sel!(paste:), ns_string!("v")),
            (ns_string!("Select All"), sel!(selectAll:), ns_string!("a")),
        ],
    );
    let windows = menu(
        ns_string!("Window"),
        &[
            (
                ns_string!("Minimize"),
                sel!(performMiniaturize:),
                ns_string!("m"),
            ),
            (ns_string!("Zoom"), sel!(performZoom:), ns_string!("")),
            line,
            (
                ns_string!("Bring All to Front"),
                sel!(arrangeInFront:),
                ns_string!(""),
            ),
        ],
    );
    let bar = NSMenu::new(mtm);
    for menu in [&own, &file, &edit, &windows] {
        let item = NSMenuItem::new(mtm);
        item.setSubmenu(Some(menu));
        bar.addItem(&item);
    }
    NSApplication::sharedApplication(mtm).setWindowsMenu(Some(&windows));
    bar
}

fn add_item(
    menu: &NSMenu,
    title: &NSString,
    action: objc2::runtime::Sel,
    key: &NSString,
) -> Retained<NSMenuItem> {
    unsafe { menu.addItemWithTitle_action_keyEquivalent(title, Some(action), key) }
}

/// Letters and digits; other keys stay without a hint.
fn show_shortcut(item: &NSMenuItem, binding: Binding) {
    let key = key_label(binding.key);
    if key.chars().count() != 1 || !key.chars().all(char::is_alphanumeric) {
        return;
    }
    let held = binding.modifiers;
    let mut mask = NSEventModifierFlags::empty();
    mask.set(NSEventModifierFlags::Shift, held.shift);
    mask.set(NSEventModifierFlags::Control, held.control);
    mask.set(NSEventModifierFlags::Option, held.alt);
    mask.set(NSEventModifierFlags::Command, held.meta);
    item.setKeyEquivalent(&NSString::from_str(&key.to_lowercase()));
    item.setKeyEquivalentModifierMask(mask);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_belongs_to_one_process_until_it_ends() {
        let folder = std::env::temp_dir().join(format!("shot-lock-{}", std::process::id()));
        let first = own(&folder, Duration::ZERO);
        assert!(matches!(first, Ok(Some(_))));
        assert!(matches!(own(&folder, Duration::ZERO), Ok(None)));
        let lock = folder.join("lock");
        let mut access = std::fs::metadata(&lock).unwrap().permissions();
        access.set_readonly(true);
        std::fs::set_permissions(&lock, access).unwrap();
        assert!(own(&folder, Duration::ZERO).is_err(), "not to be locked");
        std::fs::remove_file(&lock).unwrap();
        drop(first);
        assert!(matches!(own(&folder, Duration::ZERO), Ok(Some(_))));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
