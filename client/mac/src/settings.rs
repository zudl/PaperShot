use std::cell::RefCell;
use std::path::{Path, PathBuf};

use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, class, msg_send};
use objc2_app_kit::{NSModalResponseOK, NSOpenPanel, NSWindowStyleMask};
use objc2_foundation::{
    NSArray, NSBundle, NSError, NSFileManager, NSHomeDirectoryForUser, NSSearchPathDirectory,
    NSSearchPathDomainMask, NSString, NSURL, NSUserName, ns_string,
};
use papershot_core::captures::Busy;
use papershot_core::event::Key;
use papershot_core::geometry::Size;
use papershot_core::keymap::{Binding, Platform};
use papershot_core::saved::Media;
use papershot_core::settings::window::{Command, SIZE, Window};
use papershot_core::settings::{self, Shell};
use papershot_core::surface::{Effect, Window as _};

use crate::capture::writer::dates;
use crate::host::{Host, Kind, keys};
use crate::hotkeys::Hotkey;
use crate::{app, editor};

pub(crate) mod account;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

pub type State = settings::State<System>;

#[derive(Default)]
pub struct System {
    window: RefCell<Option<Host<Window>>>,
}

impl Shell for System {
    type Hotkey = Hotkey;
    const PLATFORM: Platform = Platform::Mac;

    fn has_key(&self, key: Key) -> bool {
        keys::code(key).is_some()
    }

    fn register(&self, id: u32, binding: Binding) -> Option<Hotkey> {
        Hotkey::register(id, binding)
    }

    fn login(&self) -> (bool, &'static str) {
        login_status().describe()
    }

    fn login_waits(&self) -> bool {
        login_status() == LoginStatus::Approval
    }

    fn open_login_items(&self) {
        let _: () = unsafe { msg_send![class!(SMAppService), openSystemSettingsLoginItems] };
    }

    fn set_login(&self, on: bool) -> Result<(), String> {
        match login_status() {
            LoginStatus::Unavailable => Err("Open the app bundle to change this setting.".into()),
            status if on == status.describe().0 => Ok(()),
            _ => apply_login(on),
        }
    }

    fn is_installed(&self) -> bool {
        let real = |path: PathBuf| std::fs::canonicalize(path).ok();
        let user = NSHomeDirectoryForUser(Some(&NSUserName()));
        let home = user.and_then(|home| real(home.to_string().into()));
        // A run with a home of its own is a trial.
        let own = home.filter(|home| std::env::home_dir().and_then(real).as_ref() == Some(home));
        let at = std::env::current_exe().ok().and_then(real);
        let (Some(home), Some(at)) = (own, at) else {
            return false;
        };
        at.starts_with("/Applications") || at.starts_with(home.join("Applications"))
    }

    fn busy(&self) -> Option<Busy> {
        app::busy()
    }

    fn moment(&self, ms: u64) -> (String, String) {
        (dates("MMM d")(ms), dates("HH:mm")(ms))
    }

    fn media(&self, kind: Media) -> Option<PathBuf> {
        let folder = match kind {
            Media::Picture => NSSearchPathDirectory::PicturesDirectory,
            Media::Video => NSSearchPathDirectory::MoviesDirectory,
        };
        let found = NSFileManager::defaultManager()
            .URLsForDirectory_inDomains(folder, NSSearchPathDomainMask::UserDomainMask);
        Some(found.firstObject()?.path()?.to_string().into())
    }

    fn choose_folder(&self, kind: Media, at: &Path) -> Option<PathBuf> {
        let panel = NSOpenPanel::openPanel(MainThreadMarker::new()?);
        panel.setCanChooseDirectories(true);
        panel.setCanChooseFiles(false);
        panel.setCanCreateDirectories(true);
        panel.setPrompt(Some(ns_string!("Choose")));
        panel.setMessage(Some(match kind {
            Media::Picture => ns_string!("Choose a folder for saved pictures."),
            Media::Video => ns_string!("Choose a folder for saved videos."),
        }));
        let at = NSString::from_str(&at.to_string_lossy());
        panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&at)));
        if panel.runModal() != NSModalResponseOK {
            return None;
        }
        Some(panel.URL()?.path()?.to_string().into())
    }

    fn update(&self, change: impl FnOnce(&mut Window) -> Vec<Effect<Command>>) {
        if let Some(host) = self.window.borrow().clone() {
            host.update(change);
        }
    }

    fn fail(&self, what: &'static str, why: String) {
        app::fail(what, why);
    }
}

pub fn show(state: &State, mtm: MainThreadMarker) {
    let open = state.shell.window.borrow().clone();
    if let Some(host) = open {
        host.show();
        state.refresh();
        return;
    }
    let (width, height) = SIZE;
    let host = Host::open(
        mtm,
        Kind::Window {
            title: concat!(env!("APP_NAME"), " Settings"),
        },
        editor::centred(mtm, Size { width, height }, |size, _| size),
        state.window(microphones()),
        |_, command| app::settings_command(command),
        app::settings_closed,
    );
    if let Some(window) = host.window() {
        let style =
            window.styleMask() - NSWindowStyleMask::Resizable - NSWindowStyleMask::Miniaturizable;
        window.setStyleMask(style);
    }
    state.shell.window.replace(Some(host));
}

pub fn show_account(state: &State, mtm: MainThreadMarker) {
    show(state, mtm);
    state.shell.update(Window::open_account);
}

pub fn show_general(state: &State, mtm: MainThreadMarker) {
    show(state, mtm);
    state.shell.update(Window::open_general);
}

pub fn show_server(state: &State, mtm: MainThreadMarker) {
    show(state, mtm);
    state.shell.update(Window::open_server);
}

pub fn close(state: &State) {
    state.shell.window.take();
    state.closed();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginStatus {
    Off,
    On,
    Approval,
    Unavailable,
}

impl LoginStatus {
    fn describe(self) -> (bool, &'static str) {
        let note = match self {
            Self::Off => concat!("Open ", env!("APP_NAME"), " when you sign in."),
            Self::On => concat!(env!("APP_NAME"), " opens when you sign in."),
            Self::Approval => "Needs approval in macOS Login Items.",
            Self::Unavailable => "Available in the app bundle.",
        };
        (matches!(self, Self::On | Self::Approval), note)
    }
}

fn login_status_code() -> Option<isize> {
    NSBundle::mainBundle().bundleIdentifier()?;
    unsafe {
        let service: &AnyObject = msg_send![class!(SMAppService), mainAppService];
        Some(msg_send![service, status])
    }
}

fn login_status() -> LoginStatus {
    match login_status_code() {
        None => LoginStatus::Unavailable,
        Some(1) => LoginStatus::On,
        Some(2) => LoginStatus::Approval,
        Some(_) => LoginStatus::Off,
    }
}

fn apply_login(enabled: bool) -> Result<(), String> {
    unsafe {
        let service: &AnyObject = msg_send![class!(SMAppService), mainAppService];
        let result: Result<(), objc2::rc::Retained<NSError>> = if enabled {
            msg_send![service, registerAndReturnError: _]
        } else {
            msg_send![service, unregisterAndReturnError: _]
        };
        result.map_err(|error| error.localizedDescription().to_string())
    }
}

fn microphones() -> Vec<(String, String)> {
    unsafe {
        let devices: objc2::rc::Retained<NSArray<AnyObject>> =
            msg_send![class!(AVCaptureDevice), devicesWithMediaType: ns_string!("soun")];
        devices
            .iter()
            .map(|device| {
                let id: objc2::rc::Retained<NSString> = msg_send![&*device, uniqueID];
                let name: objc2::rc::Retained<NSString> = msg_send![&*device, localizedName];
                (id.to_string(), name.to_string())
            })
            .collect()
    }
}
