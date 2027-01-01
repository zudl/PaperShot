mod edit;
mod record;
mod settings;

use std::cell::{Cell, RefCell};
use std::io;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

use glib::MainLoop;
use papershot_core::canvas::Image;
use papershot_core::captures::{Busy, Captures, QUIT_TIMEOUT};
use papershot_core::document::whole;
use papershot_core::editor::Output;
use papershot_core::geometry::{PixelRect, PixelSize, Point};
use papershot_core::history::has_captures;
use papershot_core::history::writer::{Shell as _, drain};
use papershot_core::keymap::{Action, DISCARD, MENU, Platform};
use papershot_core::overlay::{self, Command, Drawn, Overlay};
use papershot_core::surface::Window as _;
use papershot_core::tools::ToolSettings;

use crate::host::{self, Display, Host, Kind, Monitor};
use crate::screen::{self, Frame};
use crate::tray::{self, Line, Tray};
use crate::update;
use crate::writer::{self, System};
use crate::{bus, dialog, instance, shortcuts};

pub use record::Recording;

struct Selection {
    frames: Vec<Frame>,
    overlays: overlay::Selection<Display, Host<Overlay>>,
    _watchdog: Sender<()>,
}

/// What the selection that opens is for.
#[derive(Clone, Default)]
struct Wish {
    annotate: Option<ToolSettings>,
    links: bool,
    records: bool,
}

type Dialog = Box<dyn FnOnce(&Captures<System>) + Send>;

pub struct App {
    pub captures: Captures<System>,
    settings: settings::State,
    tray: Tray,
    selection: RefCell<Option<Selection>>,
    /// The wish that waits for the pictures of the screen. `cancel` and another one end the wait.
    looking: RefCell<Option<Wish>>,
    looks: Cell<u32>,
    stage: RefCell<Option<record::Stage>>,
    /// The default one, for the options of the stage.
    microphone: RefCell<Option<String>>,
    history: PathBuf,
    asking: Cell<bool>,
    /// Of the dialog of Save As…, while it is open: quitting ends it.
    dialog: RefCell<Option<MainLoop>>,
    /// Asked for under it.
    quits: Cell<bool>,
    waiting: RefCell<Vec<Dialog>>,
    ends: MainLoop,
}

thread_local! {
    static APP: RefCell<Weak<App>> = const { RefCell::new(Weak::new()) };
}

pub fn with(act: impl FnOnce(&App)) {
    let app = APP.with_borrow(Weak::upgrade);
    if let Some(app) = app {
        act(&app);
    }
}

pub fn run() -> io::Result<()> {
    let data = instance::data();
    let new = !data.exists();
    let asked = instance::asked();
    // One that runs answers at once; only one that quits is waited for.
    let running = instance::own(&data, Duration::ZERO)?.is_none();
    if running && asked.is_some_and(instance::pass_on) {
        return Ok(());
    }
    let Some(_lock) = instance::own(&data, QUIT_TIMEOUT)? else {
        return Err(io::Error::other("already running"));
    };
    bus::register();
    host::start(|| with(App::monitors_changed))?;
    screen::start(&data);
    let ends = MainLoop::new(None, false);
    let app = App::start(data, new, ends.clone())?;
    if let Some(action) = asked {
        glib::idle_add_local_once(|| with(|app| app.run_action(action)));
    }
    for signal in [libc::SIGTERM, libc::SIGINT] {
        glib_unix::unix_signal_add_local(signal, || {
            // The session ends: nobody can answer a question any more.
            with(|app| {
                app.captures.saved_all(QUIT_TIMEOUT);
                app.end();
            });
            glib::ControlFlow::Continue
        });
    }
    ends.run();
    app.cancel();
    app.captures.close_all();
    // A file saved at the very end.
    app.captures.exports.wait(QUIT_TIMEOUT);
    app.settings.shell.close();
    let writer = app.captures.writer.clone();
    drop(app);
    // Its thread ends only after the upload thread, which can wait a minute for the service.
    drain(&writer, QUIT_TIMEOUT);
    Ok(())
}

type CaptureAction = fn(&App) -> io::Result<()>;

fn handler(action: &Action) -> Option<CaptureAction> {
    Some(match action.id {
        "capture.area.copy" => |app| app.select(Wish::default()),
        "capture.area.link" => |app| {
            app.select(Wish {
                links: true,
                ..Wish::default()
            })
        },
        "capture.area.annotate" => |app| {
            app.select(Wish {
                annotate: Some(app.settings.tools()),
                ..Wish::default()
            })
        },
        "capture.screen.copy" => App::take_screen,
        "capture.previous.copy" => |app| app.take_previous(Output::Copy),
        "record.toggle" => App::toggle_recording,
        "editor.openLatest" => |app| {
            app.captures.open_editor(None);
            Ok(())
        },
        "library.open" => |app| {
            app.captures.open_library();
            Ok(())
        },
        _ => return None,
    })
}

const NO_SCREEN: &str = "Could not capture the screen.";

impl App {
    fn start(data: PathBuf, new: bool, ends: MainLoop) -> io::Result<Rc<Self>> {
        let settings =
            settings::State::load(data.join("settings.json"), settings::Shell::default());
        settings.started(new);
        let history = data.join("history");
        let writer = writer::start(System, history.clone(), settings.retention_days());
        let captures = Captures::new(System, writer, &settings.server(), settings.ways.clone());
        let tray = Tray::start(menu, |open| {
            // Stop is in this menu: open, it is of the recording itself.
            with(|app| app.captures.recording.borrow().hold(open));
        })?;
        let app = Rc::new(Self {
            captures,
            settings,
            tray,
            selection: RefCell::default(),
            looking: RefCell::default(),
            looks: Cell::default(),
            stage: RefCell::default(),
            microphone: RefCell::default(),
            history,
            asking: Cell::default(),
            dialog: RefCell::default(),
            quits: Cell::default(),
            waiting: RefCell::default(),
            ends,
        });
        APP.set(Rc::downgrade(&app));
        let run = |action| with(|app| app.run_action(action));
        shortcuts::start(run, || with(|app| app.shortcuts_changed()));
        if let Err(error) = instance::listen(run) {
            eprintln!("No commands from outside: {error}");
        }
        app.settings.register();
        app.captures.refresh_account();
        let (updates, ways) = (&app.settings.updates, &app.settings.ways);
        updates.watch::<update::System>(&data, System, ways, |news| {
            with(|app| {
                app.settings.update_heard(news);
                if app.settings.updates.ready().is_some() {
                    app.tray.update();
                }
                app.tray.refresh();
            });
        });
        Ok(app)
    }

    fn shortcuts_changed(&self) {
        self.settings.refresh();
        self.tray.refresh();
    }

    fn monitors_changed(&self) {
        // Their pictures are of what is not there any more.
        if self.selection.borrow().is_some() || self.stage.borrow().is_some() {
            self.cancel();
        }
    }

    fn run_action(&self, action: &Action) {
        let recording = self.captures.recording.borrow().running().is_some();
        if self.asking.get() && !(recording && action.id == "record.toggle") {
            return;
        }
        if let Some(Err(error)) = handler(action).map(|run| run(self)) {
            self.fail(NO_SCREEN, &error.to_string());
        }
    }

    fn take_screen(&self) -> io::Result<()> {
        // It would take the frame without what is drawn on it, a redaction too.
        if let Some(selection) = self.selection.borrow().as_ref()
            && selection.overlays.annotated().is_some()
        {
            return Ok(());
        }
        let monitors = host::monitors()?;
        let pointer = host::pointer();
        let under = pointer.and_then(|at| {
            let mut all = monitors.iter();
            all.find(|monitor| on_monitor(monitor, at).is_some())
        });
        match (under, monitors.as_slice()) {
            (Some(monitor), _) | (None, [monitor]) => {
                self.take_monitor(monitor.display, None, Output::Copy);
                Ok(())
            }
            // Wayland does not say where the pointer is: a click in the selection does.
            _ => self.select(Wish::default()),
        }
    }

    fn take_previous(&self, output: Output) -> io::Result<()> {
        let previous = self.captures.previous.get();
        let Some((display, area)) = previous else {
            self.notify("No last area yet.");
            return Ok(());
        };
        if let Some(selection) = self.selection.borrow().as_ref()
            && selection.overlays.annotates()
        {
            if let Some(overlay) = selection.overlays.get(display) {
                let text = host::shared_drawing()?;
                overlay.update(|overlay| overlay.annotate(area, &*text));
            }
            return Ok(());
        }
        if self.chooses_recording() {
            return self.open_stage(display, area);
        }
        self.take_monitor(display, Some(area), output);
        Ok(())
    }

    fn select(&self, wish: Wish) -> io::Result<()> {
        if let Some(selection) = self.selection.borrow().as_ref() {
            selection.overlays.links.set(wish.links);
            selection.overlays.record(wish.records);
            selection.overlays.switch(wish.annotate.as_ref());
            return Ok(());
        }
        // Pressed again before the pictures are there.
        if let Some(waits) = self.looking.borrow_mut().as_mut() {
            *waits = wish;
            return Ok(());
        }
        self.clear();
        self.looking.replace(Some(wish));
        let look = self.looks.get();
        screen::frames(None, move |frames| {
            with(|app| {
                if app.looks.get() != look {
                    return;
                }
                let Some(wish) = app.looking.take() else {
                    return;
                };
                let shown = frames.and_then(|frames| app.show(frames, wish));
                if let Err(error) = shown {
                    app.cancel();
                    app.fail(NO_SCREEN, &error.to_string());
                }
            });
        });
        Ok(())
    }

    fn show(&self, frames: Vec<Frame>, wish: Wish) -> io::Result<()> {
        let monitors = host::monitors()?;
        let pointer = host::pointer();
        let held = Rc::new(Cell::new(host::held()));
        let mut selection = Selection {
            frames,
            overlays: overlay::Selection::new(wish.annotate.is_some()),
            _watchdog: watchdog(),
        };
        let mut active = None;
        for frame in &selection.frames {
            let display = frame.display;
            let mut known = monitors.iter();
            let Some(monitor) = known.find(|monitor| monitor.display == display).copied() else {
                continue;
            };
            let size = frame.image.size;
            let at = pointer.and_then(|at| on_monitor(&monitor, at));
            let at = at.map(|at| to_picture(&monitor, size, at));
            let overlay = Overlay::new(
                frame.image.clone(),
                Vec::new(),
                Platform::Linux,
                self.settings.keymap(),
                held.clone(),
                at,
                wish.annotate.clone(),
            );
            let kind = Kind::Overlay {
                size,
                scale: frame.scale,
            };
            let handle = Host::open(
                kind,
                monitor.bounds,
                overlay,
                move |host, command| with(|app| app.command(host, monitor, size, command)),
                || {
                    with(|app| {
                        if app.selection.borrow().is_some() {
                            app.cancel();
                        }
                    });
                },
            );
            let handle = handle.inspect_err(|_| selection.overlays.close())?;
            if at.is_some() {
                active = Some(handle.clone());
            }
            selection.overlays.add(display, handle);
        }
        selection.overlays.links.set(wish.links);
        selection.overlays.record(wish.records);
        self.selection.replace(Some(selection));
        if let Some(active) = active {
            active.take_keyboard();
        }
        if let Some(recording) = self.captures.recording.borrow().running() {
            recording.raise();
        }
        Ok(())
    }

    fn command(&self, host: &Host<Overlay>, monitor: Monitor, size: PixelSize, command: Command) {
        let selection = self.selection.borrow();
        let output = selection.as_ref().map(|open| open.overlays.output());
        drop(selection);
        let output = output.unwrap_or(Output::Copy);
        let display = monitor.display;
        let done = match command {
            Command::Commit { area, .. } if self.chooses_recording() => {
                self.open_stage(display, area)
            }
            Command::Commit { area, .. } => {
                self.take_monitor(display, Some(area), output);
                Ok(())
            }
            Command::PreviousArea => self.take_previous(output),
            Command::TakeKeyboard => {
                host.take_keyboard();
                Ok(())
            }
            Command::MovePointer(at) => {
                let across = f64::from(monitor.bounds.width) / f64::from(size.width);
                let down = f64::from(monitor.bounds.height) / f64::from(size.height);
                host::move_pointer(Point::new(
                    f64::from(monitor.bounds.x) + at.x * across,
                    f64::from(monitor.bounds.y) + at.y * down,
                ));
                Ok(())
            }
            Command::Annotating => {
                if let Some(selection) = self.selection.borrow().as_ref() {
                    selection.overlays.rest(display);
                }
                Ok(())
            }
            Command::Finish {
                area,
                drawn,
                output,
            } => {
                if let Some((image, scale)) = self.frozen(display) {
                    self.captures
                        .keep(display, image, scale, area, drawn, output);
                }
                Ok(())
            }
            Command::Remember(tools) => {
                self.settings.remember(&tools);
                Ok(())
            }
        };
        if let Err(error) = done {
            self.fail(NO_SCREEN, &error.to_string());
        }
    }

    fn take_monitor(&self, display: Display, area: Option<PixelRect>, output: Output) {
        if let Some(frozen) = self.frozen(display) {
            return self.keep(display, frozen, area, output);
        }
        self.clear();
        let look = self.looks.get();
        screen::frames(Some(display), move |frames| {
            with(|app| {
                if app.looks.get() != look {
                    return;
                }
                let frame = frames.map(|mut frames| frames.pop());
                match frame {
                    Ok(Some(Frame { image, scale, .. })) => {
                        app.keep(display, (image, scale), area, output);
                    }
                    Ok(None) => app.fail(NO_SCREEN, "The display is no longer available."),
                    Err(error) => app.fail(NO_SCREEN, &error.to_string()),
                }
            });
        });
    }

    fn keep(
        &self,
        display: Display,
        (image, scale): (Image, f64),
        area: Option<PixelRect>,
        output: Output,
    ) {
        let area = area.unwrap_or_else(|| whole(image.size));
        let drawn = Drawn::default();
        self.captures
            .keep(display, image, scale, area, drawn, output);
    }

    fn frozen(&self, display: Display) -> Option<(Image, f64)> {
        let selection = self.selection.borrow();
        let mut frames = selection.as_ref()?.frames.iter();
        let frame = frames.find(|frame| frame.display == display)?;
        Some((frame.image.clone(), frame.scale))
    }

    /// Before a new picture: nothing of ours is over the screen.
    fn clear(&self) {
        let covered = self.selection.borrow().is_some() || self.covers();
        self.cancel();
        if covered {
            screen::settle();
        }
    }

    fn cancel(&self) {
        self.looks.set(self.looks.get().wrapping_add(1));
        self.looking.take();
        let stage = self.stage.take();
        drop(stage);
        // Taken first: closing an overlay asks for the same again.
        if let Some(selection) = self.selection.take() {
            selection.overlays.close();
        }
        self.present_waiting();
    }

    /// Runs `dialog` now, or after the selection or the question that is open.
    fn present(&self, dialog: Dialog) {
        let covered = self.selection.borrow().is_some() || self.covers();
        if self.asking.get() || covered {
            self.waiting.borrow_mut().push(dialog);
        } else {
            dialog(&self.captures);
        }
    }

    /// One after the other: each can open what the next one has to wait for.
    fn present_waiting(&self) {
        for dialog in self.waiting.take() {
            System.post(move || with(|app| app.present(dialog)));
        }
    }

    fn notify(&self, message: &str) {
        eprintln!("{message}");
        let said = message.to_owned();
        tray::notify(message, move || {
            System.post(move || {
                with(|app| {
                    app.present(Box::new(move |_| {
                        let (what, why) = said.split_once('\n').unwrap_or((&said, ""));
                        dialog::tell(what, why);
                    }));
                });
            });
        });
    }

    fn fail(&self, what: &str, why: &str) {
        self.notify(&format!("{what}\n{why}"));
    }

    /// In a notification, else in a window.
    pub fn tell(&self, what: &'static str, why: String) {
        self.fail(what, &why);
    }

    fn busy(&self) -> Option<Busy> {
        let choosing = self.selection.borrow().is_some() || self.stage.borrow().is_some();
        self.captures.busy(choosing, self.settings.unconfirmed())
    }

    /// Under the dialog of Save As… after it: a question of ours needs it gone.
    fn quit(&self) {
        if let Some(dialog) = &*self.dialog.borrow() {
            self.quits.set(true);
            return dialog.quit();
        }
        if self.captures.may_quit() && self.captures.saved_all(QUIT_TIMEOUT) {
            self.end();
        }
    }

    fn end(&self) {
        if let Some(dialog) = self.dialog.take() {
            dialog.quit();
        }
        self.ends.quit();
    }
}

/// Built when it opens.
fn menu() -> Vec<Line> {
    let mut lines = Vec::new();
    with(|app| {
        let placing = app.captures.is_placing();
        if app.asking.get() && !placing {
            return;
        }
        let item = |title: String, enabled, keys, chosen: Rc<dyn Fn()>| Line::Item {
            title,
            enabled,
            keys,
            chosen,
        };
        let quit = item("Quit".into(), true, Vec::new(), Rc::new(|| with(App::quit)));
        if placing {
            return lines.push(quit);
        }
        if let Some((sizes, _)) = app.captures.glance() {
            let open = || with(|app| app.chosen(Action::find("library.open")));
            lines.push(item(sizes.join(" · ☁ "), true, Vec::new(), Rc::new(open)));
            lines.push(Line::Separator);
        }
        let recording = app.captures.recording.borrow().running().is_some();
        let area = app.captures.previous.get().is_some();
        let keymap = app.settings.keymap();
        for (index, group) in MENU.iter().enumerate() {
            for action in group.iter().map(|id| Action::find(id)) {
                let title = action.menu_title(recording, app.settings.taken(action));
                let enabled = action.is_enabled(area, || has_captures(&app.history));
                let ours = keymap.bindings(action).first().copied();
                let keys = shortcuts::menu_keys(action, ours);
                let chosen = move || with(|app| app.chosen(action));
                lines.push(item(title, enabled, keys, Rc::new(chosen)));
            }
            if index == 0 && recording {
                let discard = || with(|app| papershot_core::recorder::discard(&app.captures));
                lines.push(item(DISCARD.into(), true, Vec::new(), Rc::new(discard)));
            }
            lines.push(Line::Separator);
        }
        if let Some((title, enabled)) = app.settings.updates.line(app.busy()) {
            let offer = || {
                with(|app| {
                    if let Some(ready) = app.settings.updates.ready() {
                        ready.offer::<update::System>(&System);
                    }
                });
            };
            lines.push(item(title, enabled, Vec::new(), Rc::new(offer)));
        }
        let settings = || with(|app| app.preferences(|_| {}));
        lines.push(item(
            "Settings…".into(),
            true,
            Vec::new(),
            Rc::new(settings),
        ));
        lines.push(quit);
    });
    lines
}

/// Until a menu that closed is gone from the screen.
const FADE: Duration = Duration::from_millis(300);

impl App {
    /// In the menu.
    fn chosen(&self, action: &'static Action) {
        let recording = self.captures.recording.borrow().running().is_some();
        let begins = action.id == "record.toggle" && !recording;
        if begins || action.id.starts_with("capture.") {
            // The menu would be in the picture.
            glib::timeout_add_local_once(FADE, || with(|app| app.run_action(action)));
        } else {
            self.run_action(action);
        }
    }
}

/// `at`: of the desktop. In the pixels of the desktop, from the corner of `monitor`.
fn on_monitor(monitor: &Monitor, at: Point) -> Option<Point> {
    let PixelRect {
        x,
        y,
        width,
        height,
    } = monitor.bounds;
    let own = Point::new(at.x - f64::from(x), at.y - f64::from(y));
    let inside = |at: f64, all: u32| (0.0..f64::from(all)).contains(&at);
    (inside(own.x, width) && inside(own.y, height)).then_some(own)
}

/// `at`: as `on_monitor` gives it. In the pixels of a picture of `monitor`.
fn to_picture(monitor: &Monitor, size: PixelSize, at: Point) -> Point {
    let along = |at: f64, all: u32, picture: u32| at * f64::from(picture) / f64::from(all.max(1));
    Point::new(
        along(at.x, monitor.bounds.width, size.width),
        along(at.y, monitor.bounds.height, size.height),
    )
}

/// The overlays take all input: a main thread that hangs under them locks the user out.
fn watchdog() -> Sender<()> {
    const PATIENCE: Duration = Duration::from_secs(10);
    let (sender, open) = channel();
    thread::spawn(move || {
        while let Err(RecvTimeoutError::Timeout) = open.recv_timeout(Duration::from_secs(1)) {
            let (alive, answer) = channel();
            System.post(move || {
                let _ = alive.send(());
            });
            if answer.recv_timeout(PATIENCE).is_err() {
                eprintln!("The main thread hangs under a selection.");
                std::process::abort();
            }
        }
    });
    sender
}
