use std::cell::{Cell, RefCell};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread;

use glib::MainLoop;
use glib::VariantDict;
use glib::variant::ToVariant;

use papershot_core::captures::Busy;
use papershot_core::event::Key;
use papershot_core::geometry::Size;
use papershot_core::history::writer::Shell as _;
use papershot_core::keymap::{ACTIONS, Action, Binding, Platform};
use papershot_core::saved::Media;
use papershot_core::settings::{self, window};
use papershot_core::surface::{Effect, Window as _};
use papershot_core::update::Act;
use papershot_core::upload::account::Device;
use papershot_core::upload::flow;
use papershot_core::upload::sign_in::{SignIns, UNREADABLE, UNSAVED};

use super::{App, with};
use crate::editor::placed;
use crate::host::{self, Host, Kind};
use crate::shortcuts::Hotkey;
use crate::writer::System;
use crate::{bus, instance, login, media, shortcuts, update};

pub(super) type State = settings::State<Shell>;

#[derive(Default)]
pub(super) struct Shell {
    preferences: RefCell<Option<Host<window::Window>>>,
}

impl Shell {
    pub(super) fn close(&self) {
        let window = self.preferences.take();
        if let Some(window) = window {
            window.close();
        }
    }

    pub(super) fn window(&self) -> Option<host::WindowId> {
        self.preferences.borrow().as_ref()?.window()
    }
}

impl settings::Shell for Shell {
    type Hotkey = Hotkey;
    const PLATFORM: Platform = Platform::Linux;

    fn has_key(&self, _: Key) -> bool {
        // A missing one is refused by `register`.
        true
    }

    fn register(&self, id: u32, binding: Binding) -> Option<Hotkey> {
        // Another id is the question whether the keys are free. It comes only in an X11 session:
        // elsewhere the system keeps the keys, see `given`.
        let action = ACTIONS.get(id as usize).unwrap_or(&ACTIONS[0]);
        shortcuts::register(action, binding)
    }

    fn is_installed(&self) -> bool {
        std::env::current_exe().is_ok_and(|at| at.starts_with("/usr"))
    }

    fn given(&self, action: &Action) -> Option<String> {
        shortcuts::given(action)
    }

    fn configure(&self) {
        shortcuts::configure();
    }

    fn login(&self) -> (bool, &'static str) {
        login::login()
    }

    fn set_login(&self, on: bool) -> Result<(), String> {
        login::set_login(on)
    }

    fn busy(&self) -> Option<Busy> {
        let mut busy = None;
        with(|app| busy = app.busy());
        busy
    }

    fn moment(&self, ms: u64) -> (String, String) {
        crate::library::moment(ms)
    }

    fn media(&self, kind: Media) -> Option<PathBuf> {
        glib::user_special_dir(match kind {
            Media::Picture => glib::UserDirectory::Pictures,
            Media::Video => glib::UserDirectory::Videos,
        })
    }

    fn choose_folder(&self, kind: Media, at: &Path) -> Option<PathBuf> {
        let mut chosen = None;
        with(|app| {
            if app.asking.replace(true) {
                return;
            }
            chosen = choose_folder(self.window(), kind, at);
            app.asking.set(false);
            app.present_waiting();
        });
        chosen
    }

    fn update(&self, change: impl FnOnce(&mut window::Window) -> Vec<Effect<window::Command>>) {
        let window = self.preferences.borrow().clone();
        if let Some(window) = window {
            window.update(change);
        }
    }

    fn fail(&self, what: &'static str, why: String) {
        // Also while the settings are read, before there is an application.
        System.post(move || with(|app| app.tell(what, why)));
    }
}

impl flow::Shell for System {
    const PLATFORM: Platform = Platform::Linux;

    fn computer() -> Option<String> {
        Some(glib::host_name().into())
    }

    fn load(&self, base: &str) -> Result<Option<Device>, &'static str> {
        sign_ins().load(base).map_err(|_| UNREADABLE)
    }

    fn store(&self, base: &str, device: &Device) -> Result<(), &'static str> {
        sign_ins().store(base, device).map_err(|_| UNSAVED)
    }

    fn delete(&self, base: &str) -> Result<(), &'static str> {
        sign_ins().delete(base).map_err(|_| UNSAVED)
    }

    fn open_browser(&self, url: &str) -> bool {
        gio::AppInfo::launch_default_for_uri(url, gio::AppLaunchContext::NONE).is_ok()
    }
}

fn sign_ins() -> SignIns {
    SignIns::new(&instance::data(), |_| {})
}

/// Of the portal, which every desktop fills with its own dialog. Runs the main loop until then.
fn choose_folder(owner: Option<host::WindowId>, kind: Media, at: &Path) -> Option<PathBuf> {
    let title = match kind {
        Media::Picture => "Folder for saved pictures",
        Media::Video => "Folder for saved videos",
    };
    let owner = owner.map_or_else(String::new, |window| format!("x11:{window:x}"));
    let mut folder = at.as_os_str().as_bytes().to_vec();
    folder.push(0);
    let waits = MainLoop::new(None, false);
    // Outer: whether there is an answer.
    let chosen = Rc::new(Cell::new(None::<Option<PathBuf>>));
    let (done, answer) = (waits.clone(), chosen.clone());
    bus::request(
        ("org.freedesktop.portal.FileChooser", "OpenFile"),
        |token| {
            let options = VariantDict::new(None);
            options.insert("handle_token", token);
            options.insert("directory", true);
            options.insert("modal", true);
            options.insert("current_folder", folder);
            (owner, title, options).to_variant()
        },
        move |answered| {
            let uris = answered.and_then(|results| {
                let uris = results.lookup::<Vec<String>>("uris");
                uris.map_err(io::Error::other)
            });
            let path = uris.ok().flatten().and_then(|uris| {
                let (path, _) = glib::filename_from_uri(uris.first()?).ok()?;
                Some(path)
            });
            answer.set(Some(path));
            done.quit();
        },
    );
    // One that failed at once has answered already, and nothing would end the loop.
    let at_once = chosen.take();
    at_once.unwrap_or_else(|| {
        waits.run();
        chosen.take().flatten()
    })
}

impl App {
    /// `then`: the window is there.
    pub(super) fn preferences(&self, then: impl FnOnce(&App) + Send + 'static) {
        if self.show_preferences() {
            return then(self);
        }
        // Another process looks for them, for some tenths of a second.
        thread::spawn(move || {
            let microphones = media::microphones();
            System.post(move || {
                with(|app| {
                    let opened = app.show_preferences() || {
                        let opened = app.open_preferences(microphones);
                        app.told("Could not open the settings.", opened).is_some()
                    };
                    if opened {
                        then(app);
                    }
                });
            });
        });
    }

    fn show_preferences(&self) -> bool {
        let open_already = self.settings.shell.preferences.borrow().clone();
        let Some(host) = open_already.filter(|host| host.window().is_some()) else {
            return false;
        };
        self.hide_stage(true);
        host.show();
        self.settings.refresh();
        true
    }

    fn open_preferences(&self, microphones: io::Result<Vec<(String, String)>>) -> io::Result<()> {
        let monitor = host::current_monitor()?;
        let (width, height) = window::SIZE;
        let microphones = microphones.unwrap_or_else(|error| {
            self.fail("Could not list microphones.", &error.to_string());
            Vec::new()
        });
        let host = Host::open(
            Kind::FixedWindow {
                title: concat!(env!("APP_NAME"), " Settings"),
            },
            placed(monitor, Size { width, height }),
            self.settings.window(microphones),
            |_, command| with(|app| app.settings_command(command)),
            || {
                with(|app| {
                    app.settings.shell.preferences.take();
                    app.settings.closed();
                    app.captures.account(&window::Command::CancelConnect);
                    app.hide_stage(false);
                });
            },
        )?;
        self.hide_stage(true);
        host.show();
        self.settings.shell.preferences.replace(Some(host));
        Ok(())
    }

    fn settings_command(&self, command: window::Command) {
        if self.captures.account(&command) {
            return;
        }
        let before = self.settings.retention_days();
        if let window::Command::Update(Act::Show) = command
            && let Some(ready) = self.settings.updates.ready()
        {
            ready.show::<update::System>(&System);
        }
        self.settings.apply(command);
        self.captures.rebind(&self.settings.keymap());
        self.tray.refresh();
        let days = self.settings.retention_days();
        if days != before {
            self.captures.retain(days);
        }
    }
}
