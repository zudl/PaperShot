use std::cell::{Cell, RefCell};
use std::io;
use std::thread;
use std::time::Duration;

use glib::{ControlFlow, SourceId};
use papershot_core::document::whole;
use papershot_core::geometry::{PixelRect, PixelSize, Point, Rect};
use papershot_core::history::writer::Shell as _;
use papershot_core::keymap::Platform;
use papershot_core::recorder::area::{Controls, Frame, Options, Setup};
use papershot_core::recorder::{Bar, Command, Edge, Flow, Job, Plan, Shell, beside, outline};
use papershot_core::settings::Recording as Settings;
use papershot_core::surface::Window as _;

use super::{App, Wish, with};
use crate::exchange::Claim;
use crate::host::{self, Display, Host, Kind, Monitor};
use crate::media::{self, Handle};
use crate::screen;
use crate::writer::System;

pub struct Recording {
    control: Handle,
    bar: Host<Bar>,
    /// The bar, outside the area.
    fits: bool,
    outline: Vec<Host<Edge>>,
    timer: Cell<Option<SourceId>>,
}

impl Recording {
    /// `area`: of the desktop. The bar and the outline lie outside it, as nothing leaves them out
    /// of the picture; over a whole monitor there is neither, and the icon and the shortcut stop.
    fn open(
        control: Handle,
        area: PixelRect,
        monitor: Monitor,
        settings: &Settings,
    ) -> io::Result<Self> {
        let edges = outline(area, monitor.bounds, monitor.scale, Edge::WIDTH);
        let size = Bar::size(settings.format);
        let place = beside(area, monitor.room, monitor.scale, size);
        let bar = Host::open(
            Kind::Panel,
            place,
            Bar::new(settings.format, Platform::Linux),
            |_, command| with(|app| app.recorder_command(command)),
            || {},
        )?;
        bar.hide();
        let mut recording = Self {
            control,
            bar,
            fits: !overlaps(place, area),
            outline: Vec::new(),
            timer: Cell::default(),
        };
        for side in edges.into_iter().filter(|side| !overlaps(*side, area)) {
            if side.width == 0 || side.height == 0 {
                continue;
            }
            let edge = Host::open(
                Kind::Outline,
                side,
                Edge(Rect::default()),
                |_, ()| {},
                || {},
            );
            let edge = edge.inspect_err(|_| recording.close())?;
            edge.hide();
            recording.outline.push(edge);
        }
        Ok(recording)
    }

    /// Until the first picture nothing says that it records.
    fn show(&self) {
        if self.fits {
            self.bar.bring_back();
        }
        self.outline.iter().for_each(|side| side.bring_back());
    }

    /// Stop is always there: a selection opens above the other windows.
    pub fn raise(&self) {
        self.bar.raise();
    }

    fn close(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        self.bar.close();
        for side in &self.outline {
            side.close();
        }
    }
}

fn overlaps(one: PixelRect, other: PixelRect) -> bool {
    let apart = |start: i32, length: u32, from: i32, all: u32| {
        start + length as i32 <= from || from + all as i32 <= start
    };
    !apart(one.x, one.width, other.x, other.width)
        && !apart(one.y, one.height, other.y, other.height)
}

pub(super) struct Stage {
    monitor: Monitor,
    /// Of its own picture; what is around the area here lies on the desktop, in its pixels.
    size: PixelSize,
    setup: Cell<Setup>,
    frame: Host<Frame>,
    controls: Vec<Host<Controls>>,
    options: RefCell<Option<Host<Options>>>,
    hidden: Cell<bool>,
}

fn ask(command: Command) {
    with(|app| app.recorder_command(command));
}

impl Stage {
    /// `area`: in pixels of the picture of the monitor, `size` large.
    fn open(monitor: Monitor, size: PixelSize, area: PixelRect) -> io::Result<Self> {
        let origin = (monitor.bounds.x, monitor.bounds.y);
        let visible = shifted(monitor.room, (-origin.0, -origin.1));
        let placed = shifted(monitor.place(size, area), (-origin.0, -origin.1));
        let setup = Setup::new(
            Platform::Linux,
            placed,
            monitor.bounds.size(),
            visible,
            monitor.scale,
        );
        let places = setup.places();
        let frame = Host::open(
            Kind::Panel,
            shifted(places.frame, origin),
            Frame::new(setup),
            |_, command| ask(command),
            || {},
        )?;
        let mut stage = Self {
            monitor,
            size,
            setup: Cell::new(setup),
            frame,
            controls: Vec::new(),
            options: RefCell::default(),
            hidden: Cell::default(),
        };
        let all = Controls::all(Platform::Linux, &stage.told(false));
        for (controls, place) in all.into_iter().zip(places.controls) {
            let kind = if controls.takes_keyboard() {
                Kind::Controls
            } else {
                Kind::Panel
            };
            let place = shifted(place, origin);
            let window = Host::open(kind, place, controls, |_, command| ask(command), || {})?;
            stage.controls.push(window);
        }
        stage.take_keyboard();
        Ok(stage)
    }

    fn origin(&self) -> (i32, i32) {
        (self.monitor.bounds.x, self.monitor.bounds.y)
    }

    /// In pixels of the picture.
    fn area(&self) -> PixelRect {
        let area = self.setup.get().area();
        let desktop = self.monitor.bounds.size();
        let along = |at: i64, all: u32, own: u32| {
            (at as f64 * f64::from(own) / f64::from(all.max(1))).round() as i32
        };
        let across = |at| along(at, desktop.width, self.size.width);
        let down = |at| along(at, desktop.height, self.size.height);
        let (left, top) = (i64::from(area.x), i64::from(area.y));
        let (x, y) = (across(left), down(top));
        PixelRect {
            x,
            y,
            width: (across(left + i64::from(area.width)) - x) as u32,
            height: (down(top + i64::from(area.height)) - y) as u32,
        }
        .within(self.size)
    }

    /// For the controls, which write the size of the area: that of the file.
    fn told(&self, options: bool) -> Setup {
        let all = whole(self.size);
        let mut told = Setup::new(Platform::Linux, self.area(), self.size, all, 1.0);
        if options {
            told.apply(&Command::Options);
        }
        told
    }

    /// The window with the size, the last one, has it for the whole area.
    fn take_keyboard(&self) {
        if let Some(window) = self.controls.last() {
            window.take_keyboard();
        }
    }

    fn hide(&self, hidden: bool) {
        if self.hidden.replace(hidden) == hidden {
            return;
        }
        if hidden {
            self.frame.hide();
            self.controls.iter().for_each(|window| window.hide());
        } else {
            self.frame.bring_back();
            self.controls.iter().for_each(|window| window.bring_back());
            self.take_keyboard();
        }
    }

    fn apply(&self, asked: &Command, options_of: impl FnOnce() -> Options) -> io::Result<()> {
        let mut setup = self.setup.get();
        if matches!(asked, Command::Grab(_)) {
            self.take_keyboard();
        }
        let moved = match asked {
            Command::Follow { centred } => {
                let Some(at) = host::pointer() else {
                    return Ok(());
                };
                // Also beside the monitor.
                let (x, y) = self.origin();
                let at = Point::new(at.x - f64::from(x), at.y - f64::from(y));
                setup.follow(at, *centred)
            }
            asked => setup.apply(asked),
        };
        self.setup.set(setup);
        if !moved {
            return Ok(());
        }
        let (places, origin) = (setup.places(), self.origin());
        self.frame.place(shifted(places.frame, origin));
        self.frame.update(|frame| frame.show(&setup));
        let told = self.told(places.options.is_some());
        for (window, place) in self.controls.iter().zip(places.controls) {
            window.update(|controls| controls.show(&told));
            window.place(shifted(place, origin));
        }
        let mut options = self.options.borrow_mut();
        match (places.options, &*options) {
            (Some(place), Some(window)) => window.place(shifted(place, origin)),
            (Some(place), None) => {
                *options = Some(Host::open(
                    Kind::Panel,
                    shifted(place, origin),
                    options_of(),
                    |_, command| ask(command),
                    || {},
                )?);
            }
            (None, Some(window)) => {
                window.close();
                *options = None;
            }
            (None, None) => {}
        }
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.frame.close();
        for window in &self.controls {
            window.close();
        }
        if let Some(options) = self.options.take() {
            options.close();
        }
    }
}

fn shifted(area: PixelRect, (x, y): (i32, i32)) -> PixelRect {
    PixelRect {
        x: area.x + x,
        y: area.y + y,
        ..area
    }
}

impl Shell for System {
    type Running = Recording;

    fn with_flow(act: impl FnOnce(&mut Flow<Self>)) {
        with(|app| act(&mut app.captures.recording.borrow_mut()));
    }

    fn claim_later(&self) -> Claim {
        Claim::later()
    }

    fn end(&self, recording: &Recording, keep: bool) {
        let counts = recording.timer.take();
        // Before the first picture: the one still to come is from after the end.
        if keep && counts.is_some() {
            recording.control.stop();
        } else {
            recording.control.discard();
        }
        recording.timer.set(counts);
        recording.close();
    }

    fn count(&self, recording: &Recording) {
        recording.show();
        let timer = glib::timeout_add_local(Duration::from_secs(1), || {
            with(|app| app.captures.recording.borrow().tick());
            ControlFlow::Continue
        });
        recording.timer.set(Some(timer));
    }

    fn show(&self, recording: &Recording, elapsed: Duration) {
        recording.bar.update(|bar| bar.tick(elapsed));
    }

    fn hold(&self, recording: &Recording, on: bool) {
        recording.control.hold(on);
    }

    fn status(&self, note: &str) {
        with(|app| app.tray.status(note));
        // The menu asks the flow, which is in the middle of a step.
        self.post(|| with(|app| app.tray.refresh()));
    }

    fn beep(&self) {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::ConnectionExt as _;
        if let Ok((connection, _)) = x11rb::connect(None) {
            let _ = connection.bell(0);
            let _ = connection.flush();
        }
    }
}

impl App {
    pub(super) fn toggle_recording(&self) -> io::Result<()> {
        if self.captures.recording.borrow_mut().toggle() {
            return Ok(());
        }
        if self.stage.borrow().is_some() {
            return self.record();
        }
        if self.chooses_recording() {
            self.cancel();
            return Ok(());
        }
        let annotated = |selection: &super::Selection| selection.overlays.annotated().is_some();
        if self.selection.borrow().as_ref().is_some_and(annotated) {
            return Ok(());
        }
        // Another process answers, in some tenths of a second: the selection does not wait for it.
        let settings = self.settings.recording();
        thread::spawn(move || {
            let (missing, microphone) = (media::missing(&settings), media::default_microphone());
            System.post(move || {
                with(|app| {
                    app.microphone.replace(microphone);
                    if let Some(missing) = missing {
                        if app.chooses_recording() || app.stage.borrow().is_some() {
                            app.cancel();
                        }
                        app.notify(&missing);
                    }
                });
            });
        });
        self.select(Wish {
            records: true,
            ..Wish::default()
        })
    }

    pub(super) fn chooses_recording(&self) -> bool {
        let selection = self.selection.borrow();
        let open = selection.as_ref();
        open.is_some_and(|open| open.overlays.records())
            || (self.looking.borrow().as_ref()).is_some_and(|wish| wish.records)
    }

    fn recorder_command(&self, command: Command) {
        match command {
            Command::Change(recording) => {
                if let Err(error) = self.settings.set_recording(recording) {
                    // The options show what is not stored: nothing may be recorded with it.
                    self.cancel();
                    self.fail("Could not change the recording.", &error);
                }
            }
            Command::OpenSettings => {
                self.preferences(|_| {});
            }
            Command::Record => {
                if let Err(error) = self.record() {
                    self.fail("Could not record the screen.", &error.to_string());
                }
            }
            Command::Close => self.cancel(),
            Command::Stop => self.captures.recording.borrow_mut().stop(),
            Command::Hold(on) => self.captures.recording.borrow().hold(on),
            asked => {
                let stage = self.stage.borrow();
                let applied = stage.as_ref().map(|stage| {
                    stage.apply(&asked, || {
                        let microphone = self.microphone.borrow().clone();
                        Options::new(Platform::Linux, self.settings.recording(), microphone)
                    })
                });
                drop(stage);
                if let Some(Err(error)) = applied {
                    self.cancel();
                    self.fail("Could not show the area.", &error.to_string());
                }
            }
        }
    }

    pub(super) fn hide_stage(&self, hidden: bool) {
        let options = |stage: &Stage| stage.options.borrow().is_some();
        // They open again with the settings of then.
        if hidden && self.stage.borrow().as_ref().is_some_and(options) {
            self.recorder_command(Command::Options);
        }
        if let Some(stage) = self.stage.borrow().as_ref() {
            stage.hide(hidden);
        }
    }

    pub(super) fn covers(&self) -> bool {
        let stage = self.stage.borrow();
        stage.as_ref().is_some_and(|stage| !stage.hidden.get())
    }

    /// The area stays on the live screen until Record. `area`: in pixels of the picture that the
    /// selection shows of the monitor.
    pub(super) fn open_stage(&self, display: Display, area: PixelRect) -> io::Result<()> {
        let size = self.frozen(display).map(|(image, _)| image.size);
        self.cancel();
        let mut monitors = host::monitors()?.into_iter();
        let monitor = monitors.find(|monitor| monitor.display == display);
        let gone = || io::Error::other("The display is no longer available.");
        let (size, monitor) = size.zip(monitor).ok_or_else(gone)?;
        let area = self.captures.recording.borrow().area(area, size);
        if let Some(area) = area {
            if area != whole(size) {
                self.captures.previous.set(Some((display, area)));
            }
            self.stage.replace(Some(Stage::open(monitor, size, area)?));
        }
        Ok(())
    }

    fn record(&self) -> io::Result<()> {
        let stage = self.stage.take();
        let Some((monitor, size, area)) =
            stage.map(|stage| (stage.monitor, stage.size, stage.area()))
        else {
            return Ok(());
        };
        self.cancel();
        let display = monitor.display;
        if !host::monitors()?.contains(&monitor) {
            return Err(io::Error::other(CHANGED));
        }
        let Some(area) = self.captures.recording.borrow().area(area, size) else {
            return Ok(());
        };
        if area != whole(size) {
            self.captures.previous.set(Some((display, area)));
        }
        let settings = self.settings.recording();
        let (control, orders) = media::control();
        // What is really recorded can be a pixel smaller.
        let density = f64::from(size.width) / f64::from(monitor.bounds.width) * monitor.scale;
        let shown = monitor.place(size, Plan::new(area, density, &settings).area);
        let recording = Recording::open(control, shown, monitor, &settings)?;
        let (history, writer) = (self.history.clone(), self.captures.writer.clone());
        let stored = Box::new(|item, file, shown| {
            with(|app| app.captures.recorded(item, file, shown));
        });
        let (job, link) = Job::new(System, history, writer, settings.format, stored);
        let input = settings.clone();
        thread::spawn(move || {
            job.run(|path, started| {
                let cast =
                    screen::cast(display, input.cursor).map_err(|error| error.to_string())?;
                if cast.size != size {
                    return Err(CHANGED.into());
                }
                let silent = || {
                    let why = "There is no sound output, or it was disconnected.";
                    System.fail("Recording without system sound.", why.into());
                };
                media::record(cast, area, &input, path, orders, started, &silent)
            });
        });
        self.captures
            .recording
            .borrow_mut()
            .begin(recording, link, &settings);
        Ok(())
    }
}

const CHANGED: &str = "The display has changed. Choose the area again.";
