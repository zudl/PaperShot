use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use papershot_core::canvas::Color;
use papershot_core::document::whole;
use papershot_core::geometry::{PixelRect, Point};
use papershot_core::history::writer::{Shell as _, changed};
use papershot_core::keymap::Platform;
use papershot_core::recorder::area::{Controls, Frame, Options, Setup};
use papershot_core::recorder::{self as lifecycle, Bar, Command, Edge, Job, Plan, beside, outline};
use papershot_core::settings::Recording as Settings;
use papershot_core::surface::{Cursor, Surface};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, PCWSTR, Result, w};

use super::{App, cursor, settings, with};
use crate::capture::exclude_window;
use crate::exchange::Claim;
use crate::host::{self, Host, Kind};
use crate::recorder::{self, Handle, Press, Pressed};
use crate::writer::System;

pub(super) const TIMER: usize = 2;

pub(crate) struct Recording {
    control: Handle,
    bar: Host<Bar>,
    outline: Cell<Option<Outline>>,
    clicks: Cell<Option<Clicks>>,
}

impl Recording {
    /// `area`: of the desktop.
    fn open(
        control: Handle,
        press: Pressed,
        area: PixelRect,
        monitor: HMONITOR,
        settings: Settings,
    ) -> Result<Self> {
        let scale = host::scale_of(monitor)?;
        let area = Plan::new(area, scale, &settings).area;
        let clicks = settings.click_highlight.then(|| Clicks::start(press));
        let clicks = clicks.transpose()?;
        let outline = Outline::open(
            w!("Shot.Outline"),
            Edge::COLOUR,
            outline(area, host::bounds(monitor)?, scale, Edge::WIDTH),
        )?;
        let bar = Host::open(
            Kind::Panel { hidden: true },
            beside(
                area,
                host::work_area(monitor)?,
                scale,
                Bar::size(settings.format),
            ),
            Bar::new(settings.format, Platform::Windows),
            |_, command| with(|app| app.recorder_command(command)),
            || {},
        )?;
        // Only these: a recording has nothing of itself in it.
        exclude_window(outline.0.0)?;
        if let Some(window) = bar.window() {
            exclude_window(window)?;
        }
        Ok(Self {
            control,
            bar,
            outline: Cell::new(Some(outline)),
            clicks: Cell::new(clicks),
        })
    }

    /// Until the first picture nothing says that it records.
    fn show(&self) {
        let outline = self.outline.take();
        let windows = [self.bar.window(), outline.as_ref().map(|side| side.0.0)];
        for window in windows.into_iter().flatten() {
            let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
        }
        self.outline.set(outline);
    }

    /// Stop is always there: a selection opens above the other windows.
    pub fn raise(&self) {
        if let Some(window) = self.bar.window() {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let _ = unsafe { SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) };
        }
    }
}

pub(super) struct Stage {
    monitor: HMONITOR,
    /// Of the monitor on the desktop, and its scale.
    display: (PixelRect, f64),
    /// Of the monitor on the desktop.
    origin: (i32, i32),
    setup: Cell<Setup>,
    shade: Flat,
    border: Outline,
    controls: Vec<Host<Controls>>,
    options: RefCell<Option<Host<Options>>>,
    foreground: HWND,
    hidden: Cell<bool>,
}

impl Stage {
    /// `area`: of the monitor.
    fn open(monitor: HMONITOR, area: PixelRect) -> Result<Self> {
        let foreground = unsafe { GetForegroundWindow() };
        let display = host::bounds(monitor)?;
        let scale = host::scale_of(monitor)?;
        let origin = (display.x, display.y);
        let visible = shifted(host::work_area(monitor)?, (-origin.0, -origin.1));
        let setup = Setup::new(Platform::Windows, area, display.size(), visible, scale);
        let places = setup.places();
        let shade = Flat::open(
            w!("Shot.Area"),
            Some(held),
            WINDOW_EX_STYLE::default(),
            Frame::SHADE,
            shifted(places.frame, origin),
        )?;
        let border = Outline::open(
            w!("Shot.Border"),
            Frame::BORDER,
            setup.border().map(|side| shifted(side, origin)),
        )?;
        for window in [shade.0, border.0.0] {
            let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
        }
        let mut stage = Self {
            monitor,
            display: (display, scale),
            origin,
            setup: Cell::new(setup),
            shade,
            border,
            controls: Vec::new(),
            options: RefCell::new(None),
            foreground,
            hidden: Cell::new(false),
        };
        let all = Controls::all(Platform::Windows, &setup);
        for (controls, place) in all.into_iter().zip(places.controls) {
            let kind = if controls.takes_keyboard() {
                Kind::Overlay { frame: None }
            } else {
                Kind::Panel { hidden: false }
            };
            stage.controls.push(Host::open(
                kind,
                shifted(place, origin),
                controls,
                |_, command| with(|app| app.recorder_command(command)),
                || {},
            )?);
        }
        if let Some(window) = stage.keyboard() {
            let round = DWMWCP_ROUND;
            unsafe {
                let _ = DwmSetWindowAttribute(
                    window,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const round).cast(),
                    size_of_val(&round) as u32,
                );
            }
        }
        stage.take_keyboard();
        Ok(stage)
    }

    /// The window with the size, the last one, has it for the whole area.
    fn keyboard(&self) -> Option<HWND> {
        self.controls.last()?.window()
    }

    fn take_keyboard(&self) {
        if let Some(window) = self.keyboard() {
            let _ = unsafe { SetForegroundWindow(window) };
        }
    }

    fn hide(&self, hidden: bool) {
        if self.hidden.replace(hidden) == hidden {
            return;
        }
        let how = if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE };
        let flat = [self.shade.0, self.border.0.0];
        let controls = self.controls.iter().filter_map(Host::window);
        for window in flat.into_iter().chain(controls) {
            let _ = unsafe { ShowWindow(window, how) };
        }
        if !hidden {
            self.take_keyboard();
        }
    }

    /// `at` is of the desktop.
    fn on_monitor(&self, at: POINT) -> Point {
        Point::new(
            f64::from(at.x - self.origin.0),
            f64::from(at.y - self.origin.1),
        )
    }

    fn apply(&self, asked: &Command, settings: impl FnOnce() -> Settings) -> Result<()> {
        let mut setup = self.setup.get();
        let moved = match asked {
            Command::Follow { centred } => setup.follow(self.on_monitor(cursor()?), *centred),
            asked => setup.apply(asked),
        };
        self.setup.set(setup);
        if !moved {
            return Ok(());
        }
        let places = setup.places();
        put(self.shade.0, shifted(places.frame, self.origin))?;
        self.border
            .place(setup.border().map(|side| shifted(side, self.origin)))?;
        for (window, place) in self.controls.iter().zip(places.controls) {
            window.update(|controls| controls.show(&setup));
            follow(window, shifted(place, self.origin))?;
        }
        let mut options = self.options.borrow_mut();
        match (places.options, &*options) {
            (Some(place), Some(window)) => follow(window, shifted(place, self.origin))?,
            (Some(place), None) => {
                *options = Some(Host::open(
                    Kind::Panel { hidden: false },
                    shifted(place, self.origin),
                    Options::new(
                        Platform::Windows,
                        settings(),
                        settings::default_microphone(),
                    ),
                    |_, command| with(|app| app.recorder_command(command)),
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
        let front = unsafe { GetForegroundWindow() };
        if self.keyboard() == Some(front) && !self.foreground.is_invalid() {
            let _ = unsafe { SetForegroundWindow(self.foreground) };
        }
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

fn follow<S: Surface + 'static>(window: &Host<S>, place: PixelRect) -> Result<()> {
    window.window().map_or(Ok(()), |window| put(window, place))
}

fn put(window: HWND, place: PixelRect) -> Result<()> {
    let (width, height) = (place.width as i32, place.height as i32);
    let how = SWP_NOZORDER | SWP_NOACTIVATE;
    unsafe { SetWindowPos(window, None, place.x, place.y, width, height, how) }
}

unsafe extern "system" fn held(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ask = |command| with(|app| app.recorder_command(command));
    unsafe {
        match message {
            // A press raises it, over the border and the controls.
            WM_WINDOWPOSCHANGING if IsWindowVisible(window).as_bool() => {
                (*(lparam.0 as *mut WINDOWPOS)).flags |= SWP_NOZORDER;
            }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN => {
                let mut asked = None;
                with(|app| {
                    if let (Some(stage), Ok(at)) = (app.stage.borrow().as_ref(), cursor()) {
                        // Without it the capture ends at the edge of the window.
                        stage.take_keyboard();
                        asked = Some(Command::Grab(stage.on_monitor(at)));
                    }
                });
                if let Some(asked) = asked {
                    SetCapture(window);
                    ask(asked);
                }
            }
            WM_MOUSEMOVE if GetCapture() == window => {
                let centred = GetKeyState(VK_MENU.0.into()) < 0;
                ask(Command::Follow { centred });
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
            }
            WM_CAPTURECHANGED => ask(Command::Release),
            WM_SETCURSOR => {
                let mut shape = Cursor::Arrow;
                with(|app| {
                    if let (Some(stage), Ok(at)) = (app.stage.borrow().as_ref(), cursor()) {
                        shape = Frame::cursor(&stage.setup.get(), stage.on_monitor(at));
                    }
                });
                let shape = match shape {
                    Cursor::Move => IDC_SIZEALL,
                    Cursor::ResizeHorizontal => IDC_SIZEWE,
                    Cursor::ResizeVertical => IDC_SIZENS,
                    Cursor::ResizeFalling => IDC_SIZENWSE,
                    Cursor::ResizeRising => IDC_SIZENESW,
                    _ => IDC_ARROW,
                };
                if let Ok(shape) = LoadCursorW(None, shape) {
                    SetCursor(Some(shape));
                }
                return LRESULT(1);
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        LRESULT(0)
    }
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
        if keep {
            recording.control.stop();
        } else {
            recording.control.discard();
        }
        with(|app| {
            let _ = unsafe { KillTimer(Some(app.window), TIMER) };
        });
        recording.bar.close();
        recording.outline.take();
        recording.clicks.take();
    }

    fn count(&self, recording: &Recording) {
        recording.show();
        with(|app| {
            unsafe { SetTimer(Some(app.window), TIMER, 1000, None) };
        });
    }

    fn show(&self, recording: &Recording, elapsed: Duration) {
        recording.bar.update(|bar| bar.tick(elapsed));
    }

    fn hold(&self, recording: &Recording, on: bool) {
        recording.control.hold(on);
    }

    fn status(&self, note: &str) {
        with(|app| app.show_status(note));
    }

    fn beep(&self) {
        let _ = unsafe { MessageBeep(MB_OK) };
    }
}

impl App {
    pub(super) fn toggle_recording(&self) -> Result<()> {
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
        self.select(None)?;
        if let Some(selection) = self.selection.borrow().as_ref() {
            selection.overlays.record(true);
        }
        Ok(())
    }

    pub(super) fn chooses_recording(&self) -> bool {
        let selection = self.selection.borrow();
        selection
            .as_ref()
            .is_some_and(|open| open.overlays.records())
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
                if let Err(error) = self.preferences() {
                    self.fail("Could not open the settings.", &error.message());
                }
            }
            Command::Record => {
                if let Err(error) = self.record() {
                    self.fail("Could not record the screen.", &error.message());
                }
            }
            Command::Close => self.cancel(),
            Command::Stop => self.captures.recording.borrow_mut().stop(),
            Command::Hold(on) => self.captures.recording.borrow().hold(on),
            asked => {
                let stage = self.stage.borrow();
                let applied = stage
                    .as_ref()
                    .map(|stage| stage.apply(&asked, || self.settings.recording()));
                drop(stage);
                if let Some(Err(error)) = applied {
                    self.cancel();
                    self.fail("Could not show the area.", &error.message());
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

    /// The area stays on the live screen until Record. `area`: of the monitor.
    pub(super) fn open_stage(&self, monitor: HMONITOR, area: PixelRect) -> Result<()> {
        self.cancel();
        let display = host::bounds(monitor)?;
        let area = self.captures.recording.borrow().area(area, display.size());
        if let Some(area) = area {
            if area != whole(display.size()) {
                let monitor = monitor.0 as isize;
                self.captures.previous.set(Some((monitor, area)));
            }
            self.stage.replace(Some(Stage::open(monitor, area)?));
            changed(&self.system);
        }
        Ok(())
    }

    fn record(&self) -> Result<()> {
        let stage = self.stage.take();
        let chosen = stage.map(|stage| (stage.monitor, stage.display, stage.setup.get().area()));
        let Some((monitor, chosen_on, area)) = chosen else {
            return Ok(());
        };
        self.cancel();
        let now = host::bounds(monitor).and_then(|bounds| Ok((bounds, host::scale_of(monitor)?)));
        if now.ok() != Some(chosen_on) {
            self.fail(
                "Could not record the screen.",
                "The display has changed. Choose the area again.",
            );
            return Ok(());
        }
        let (display, _) = chosen_on;
        let area = self.captures.recording.borrow().area(area, display.size());
        let Some(area) = area else {
            return Ok(());
        };
        if area != whole(display.size()) {
            let monitor = monitor.0 as isize;
            self.captures.previous.set(Some((monitor, area)));
        }
        let area = PixelRect {
            x: area.x + display.x,
            y: area.y + display.y,
            ..area
        };
        let settings = self.settings.recording();
        let (control, commands) = recorder::control();
        let held = control.1.clone();
        let press = Pressed::default();
        let recording = Recording::open(control, press.clone(), area, monitor, settings.clone())?;
        let (history, orders) = (self.history.clone(), self.captures.writer.clone());
        let stored = Box::new(|item, file, shown| {
            with(|app| app.captures.recorded(item, file, shown));
        });
        let (job, link) = Job::new(
            self.system.clone(),
            history,
            orders,
            settings.format,
            stored,
        );
        let input = settings.clone();
        let system = self.system.clone();
        thread::spawn(move || {
            let silent = Rc::new(move || {
                system.fail(
                    "Recording without system sound.",
                    "Windows has no sound output, or it was disconnected.".into(),
                );
            });
            job.run(|path, started| {
                let orders = (&commands, &held);
                recorder::record(area, &input, path, orders, started, silent, press)
            });
        });
        self.captures
            .recording
            .borrow_mut()
            .begin(recording, link, &settings);
        Ok(())
    }
}

struct Flat(HWND);

impl Flat {
    /// `procedure`: `None` for one without input.
    fn open(
        class: PCWSTR,
        procedure: WNDPROC,
        ex: WINDOW_EX_STYLE,
        colour: Color,
        place: PixelRect,
    ) -> Result<Self> {
        let Color { r, g, b, a } = colour;
        let colour = COLORREF(u32::from_le_bytes([r, g, b, 0]));
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            // A brush belongs to its class: one of each.
            if GetClassInfoW(Some(instance), class, &mut WNDCLASSW::default()).is_err()
                && RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: procedure.or(Some(plain)),
                    hInstance: instance,
                    lpszClassName: class,
                    hbrBackground: CreateSolidBrush(colour),
                    ..Default::default()
                }) == 0
            {
                return Err(Error::from_thread());
            }
            let window = Self(CreateWindowExW(
                ex | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class,
                None,
                WS_POPUP,
                place.x,
                place.y,
                place.width as i32,
                place.height as i32,
                None,
                None,
                Some(instance),
                None,
            )?);
            SetLayeredWindowAttributes(window.0, COLORREF(0), a, LWA_ALPHA)?;
            Ok(window)
        }
    }
}

impl Drop for Flat {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// Around the area. Clicks go through it.
struct Outline(Flat);

impl Outline {
    fn open(class: PCWSTR, colour: Color, sides: [PixelRect; 4]) -> Result<Self> {
        let nowhere = PixelRect::default();
        let flat = Flat::open(class, None, WS_EX_TRANSPARENT, colour, nowhere)?;
        let outline = Self(flat);
        outline.place(sides)?;
        Ok(outline)
    }

    fn place(&self, sides: [PixelRect; 4]) -> Result<()> {
        let [top, bottom, left, _] = sides;
        unsafe {
            let shape = CreateRectRgn(0, 0, 0, 0);
            for side in sides {
                let (x, y) = (side.x - top.x, side.y - top.y);
                let side = CreateRectRgn(x, y, x + side.width as i32, y + side.height as i32);
                CombineRgn(Some(shape), Some(shape), Some(side), RGN_OR);
                let _ = DeleteObject(side.into());
            }
            // The system owns it from here on.
            SetWindowRgn(self.0.0, Some(shape), true);
        }
        let height = bottom.y + bottom.height as i32 - left.y;
        put(
            self.0.0,
            PixelRect {
                height: height as u32,
                ..top
            },
        )
    }
}

unsafe extern "system" fn plain(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

thread_local! {
    static PRESSED: RefCell<Pressed> = RefCell::default();
}

/// Tells a recording where the mouse is pressed, while it exists.
struct Clicks(HHOOK);

impl Clicks {
    fn start(press: Pressed) -> Result<Self> {
        PRESSED.set(press);
        let hook = unsafe {
            let module = GetModuleHandleW(None)?.into();
            SetWindowsHookExW(WH_MOUSE_LL, Some(pressed), Some(module), 0)?
        };
        Ok(Self(hook))
    }
}

impl Drop for Clicks {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

unsafe extern "system" fn pressed(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 {
            let since = Instant::now();
            PRESSED.with_borrow(|press| {
                let mut press = press.lock().unwrap();
                match wparam.0 as u32 {
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                        *press = Some(Press {
                            at: (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt,
                            since,
                            held: true,
                        });
                    }
                    WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                        if let Some(press) = press.as_mut() {
                            press.held = false;
                            press.since = since;
                        }
                    }
                    _ => {}
                }
            });
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}
