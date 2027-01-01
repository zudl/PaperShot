mod edit;
mod hotkeys;
mod record;
mod settings;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use papershot_core::brand::{FOLDER, NAME};
use papershot_core::canvas::Image;
use papershot_core::captures::{Busy, Captures, QUIT_TIMEOUT};
use papershot_core::document::whole;
use papershot_core::editor::Output;
use papershot_core::event::{Key, Modifiers};
use papershot_core::geometry::{PixelRect, Point};
use papershot_core::history::has_captures;
use papershot_core::history::writer::{Shell as _, changed, drain};
use papershot_core::keymap::{Action, Binding, DISCARD, MENU, Platform};
use papershot_core::overlay::{self, Command, Drawn, Overlay, WindowTarget};
use papershot_core::tools::ToolSettings;
use papershot_core::update as updates;
use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT,
    POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Shutdown::ShutdownBlockReasonDestroy;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
use windows::Win32::UI::Controls::{LIM_SMALL, LoadIconMetric, TDCBF_CLOSE_BUTTON, TaskDialog};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, UnregisterHotKey};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Error, HSTRING, PCWSTR, Result, w};

use crate::update;
use crate::{
    capture::{self, Capture},
    host::{self, Host, Kind},
    writer::{self, System, Task},
};

const TRAY_MESSAGE: u32 = WM_APP + 1;
const ESCAPE: i32 = 1;

struct Selection {
    frames: Vec<Capture>,
    overlays: overlay::Selection<HMONITOR, Host<Overlay>>,
    foreground: HWND,
    _watchdog: Sender<()>,
}

impl Drop for Selection {
    fn drop(&mut self) {
        unsafe {
            let foreground = GetForegroundWindow();
            let window = |frame: &Capture| self.overlays.get(frame.monitor)?.window();
            if self
                .frames
                .iter()
                .any(|frame| window(frame) == Some(foreground))
                && !self.foreground.is_invalid()
            {
                let _ = SetForegroundWindow(self.foreground);
            }
        }
        self.overlays.close();
    }
}

type Dialog = Box<dyn FnOnce(&Captures<System>) + Send>;

pub(crate) struct App {
    window: HWND,
    icon: RefCell<NOTIFYICONDATAW>,
    /// Idle, recording, an update is ready.
    icons: Cell<[HICON; 3]>,
    taskbar_created: u32,
    settings: settings::State,
    selection: RefCell<Option<Selection>>,
    stage: RefCell<Option<record::Stage>>,
    history: PathBuf,
    system: System,
    escape: Cell<bool>,
    asking: Cell<bool>,
    /// Of Save As…, while it is open: its own loop would outlive the one that quits.
    chooser: RefCell<Option<IOleWindow>>,
    /// Asked for under it.
    quits: Cell<bool>,
    /// Windows wants to end the session: no question can wait for an answer.
    ending: Cell<bool>,
    waiting: RefCell<Vec<Dialog>>,
    pub(crate) captures: Captures<System>,
    /// From other threads, with `writer::TASK_MESSAGE`.
    tasks: Receiver<Task>,
}

thread_local! {
    static APP: RefCell<Weak<App>> = const { RefCell::new(Weak::new()) };
}

pub(crate) fn with(act: impl FnOnce(&App)) {
    let app = APP.with_borrow(Weak::upgrade);
    if let Some(app) = app {
        act(&app);
    }
}

pub(crate) fn activity() {
    with(|app| app.settings.refresh_update());
}

pub fn run() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|first| first == updates::REPLACE)
    {
        return Ok(updates::replace::<update::System>()?);
    }
    unsafe {
        let mutex = CreateMutexW(
            None,
            false,
            &HSTRING::from(format!("Local\\{FOLDER}.Instance")),
        )?;
        let already_running = GetLastError() == ERROR_ALREADY_EXISTS;
        let result = if already_running { Ok(()) } else { run_tray() };
        let _ = CloseHandle(mutex);
        result
    }
}

fn run_tray() -> Result<()> {
    host::enable_per_monitor_dpi()?;
    let _thread = host::UiThread::new()?;
    host::apply_native_theme();
    let root = PathBuf::from(
        std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| Error::new(E_FAIL, "LOCALAPPDATA is missing"))?,
    )
    .join(FOLDER);
    let new = !root.exists();
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = w!("Shot.Tray");
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        if taskbar_created == 0
            || RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            }) == 0
        {
            return Err(Error::from_thread());
        }
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            class,
            // Without a frame: leaving a hidden window out of recordings can draw its caption.
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        let icons = tray_icons(instance)?;
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY_MESSAGE,
            hIcon: icons[0],
            ..Default::default()
        };
        write_wide(&mut icon.szTip, NAME);
        Shell_NotifyIconW(NIM_ADD, &icon).ok()?;
        let settings = settings::State::load(
            root.join(papershot_core::settings::FILE),
            settings::Shell::new(window),
        );
        settings.started(new);
        update::correct_entry();
        let (send_task, tasks) = channel();
        let system = System::new(window, send_task);
        let history = root.join("history");
        let writer = writer::start(system.clone(), history.clone(), settings.retention_days());
        let (server, ways) = (settings.server(), settings.ways.clone());
        let app = Rc::new(App {
            window,
            icons: Cell::new(icons),
            icon: RefCell::new(icon),
            taskbar_created,
            settings,
            selection: RefCell::new(None),
            stage: RefCell::new(None),
            history,
            system: system.clone(),
            escape: Cell::new(false),
            asking: Cell::new(false),
            chooser: RefCell::default(),
            quits: Cell::default(),
            ending: Cell::new(false),
            waiting: RefCell::default(),
            captures: Captures::new(system, writer, &server, ways),
            tasks,
        });
        APP.set(Rc::downgrade(&app));
        SetWindowLongPtrW(window, GWLP_USERDATA, std::ptr::from_ref(&app) as isize);
        app.settings.register();
        app.captures.refresh_account();
        app.settings.updates.watch::<update::System>(
            &root,
            app.system.clone(),
            &app.settings.ways,
            |news| {
                with(|app| {
                    app.settings.update_heard(news);
                    let recording = app.icon.borrow().hIcon == app.icons.get()[1];
                    if !recording {
                        app.show_status("");
                    }
                });
            },
        );
        // The first capture of a process is twice slower than the next ones.
        let _ = capture::monitors();
        let mut message = MSG::default();
        let result = loop {
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => break Err(Error::from_thread()),
                0 => break Ok(()),
                _ => {}
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        };
        app.cancel();
        app.captures.close_all();
        // A file saved at the very end.
        app.captures.exports.wait(QUIT_TIMEOUT);
        let preferences = app.settings.shell.preferences.take();
        if let Some(window) = preferences {
            window.close();
        }
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        let _ = Shell_NotifyIconW(NIM_DELETE, &*app.icon.borrow());
        let _ = DestroyWindow(window);
        let writer = app.captures.writer.clone();
        drop(app);
        // Its thread ends only after the upload thread, which can wait a minute for the service.
        drain(&writer, QUIT_TIMEOUT);
        result
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let state = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Rc<App>;
        if let Some(app) = state.as_ref() {
            let result = match message {
                TRAY_MESSAGE if matches!(lparam.0 as u32, WM_RBUTTONUP | WM_LBUTTONUP) => {
                    app.menu()
                }
                WM_HOTKEY if wparam.0 == ESCAPE as usize => app.escape(),
                WM_QUERYENDSESSION => return LRESULT(app.may_end_session().into()),
                WM_ENDSESSION => {
                    let _ = ShutdownBlockReasonDestroy(window);
                    Ok(())
                }
                WM_HOTKEY => {
                    if let Some(action) = app.settings.shell.action(wparam.0 as i32) {
                        app.run_action(action)
                    } else {
                        Ok(())
                    }
                }
                WM_SETTINGCHANGE => {
                    host::apply_native_theme();
                    app.retint()
                }
                WM_DISPLAYCHANGE => {
                    capture::forget_monitors();
                    Ok(())
                }
                WM_TIMER if wparam.0 == record::TIMER => {
                    app.captures.recording.borrow().tick();
                    Ok(())
                }
                writer::TASK_MESSAGE => {
                    for task in app.tasks.try_iter() {
                        task(app);
                    }
                    Ok(())
                }
                _ if message == app.taskbar_created => {
                    Shell_NotifyIconW(NIM_ADD, &*app.icon.borrow()).ok()
                }
                _ => return DefWindowProcW(window, message, wparam, lparam),
            };
            if let Err(error) = result {
                app.notify(&error.message());
            }
            LRESULT(0)
        } else {
            DefWindowProcW(window, message, wparam, lparam)
        }
    }
}

type CaptureAction = fn(&App) -> Result<()>;

fn handler(action: &Action) -> Option<CaptureAction> {
    Some(match action.id {
        "capture.area.copy" => |app| app.select(None),
        "capture.area.link" => |app| {
            app.select(None)?;
            if let Some(selection) = app.selection.borrow().as_ref() {
                selection.overlays.links.set(true);
            }
            Ok(())
        },
        "capture.area.annotate" => |app| app.select(Some(app.settings.tools())),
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

impl App {
    fn run_action(&self, action: &Action) -> Result<()> {
        let recording = self.captures.recording.borrow().running().is_some();
        if self.asking.get() && !(recording && action.id == "record.toggle") {
            return Ok(());
        }
        handler(action).map_or(Ok(()), |run| run(self))
    }

    fn take_screen(&self) -> Result<()> {
        // It would take the frame without what is drawn on it, a redaction too.
        if let Some(selection) = self.selection.borrow().as_ref()
            && selection.overlays.annotated().is_some()
        {
            return Ok(());
        }
        let monitor = current_monitor()?;
        self.take_monitor(monitor, None, Output::Copy)
    }

    fn take_previous(&self, output: Output) -> Result<()> {
        let (monitor, area) = self
            .captures
            .previous
            .get()
            .map(|(monitor, area)| (HMONITOR(monitor as _), area))
            .ok_or_else(|| Error::new(E_FAIL, "No last area yet."))?;
        if let Some(selection) = self.selection.borrow().as_ref()
            && selection.overlays.annotates()
        {
            if let Some(overlay) = selection.overlays.get(monitor) {
                let text = host::shared_drawing()?;
                overlay.update(|overlay| overlay.annotate(area, &*text));
            }
            return Ok(());
        }
        if self.chooses_recording() {
            return self.open_stage(monitor, area);
        }
        self.take_monitor(monitor, Some(area), output)
    }

    fn select(&self, annotate: Option<ToolSettings>) -> Result<()> {
        if let Some(selection) = self.selection.borrow().as_ref() {
            selection.overlays.links.set(false);
            selection.overlays.record(false);
            selection.overlays.switch(annotate.as_ref());
            return Ok(());
        }
        self.clear();
        let foreground = unsafe { GetForegroundWindow() };
        let desktop = window_bounds();
        let modifier_snapshot = Rc::new(Cell::new(hotkeys::held()));
        let frames = capture::monitors()?;
        let cursor = cursor()?;
        let active = current_monitor()?;
        let mut selection = Selection {
            frames,
            overlays: overlay::Selection::new(annotate.is_some()),
            foreground,
            _watchdog: watchdog(self.window),
        };
        for frame in &selection.frames {
            let bounds = frame.bounds;
            let monitor = frame.monitor;
            let relative =
                |x: i32, y: i32| Point::new(f64::from(x - bounds.x), f64::from(y - bounds.y));
            let pointer = (monitor == active).then(|| relative(cursor.x, cursor.y));
            let windows = desktop
                .iter()
                .filter_map(|(id, rect)| {
                    let at = relative(rect.left, rect.top);
                    let area = PixelRect {
                        x: at.x as i32,
                        y: at.y as i32,
                        width: (rect.right - rect.left) as u32,
                        height: (rect.bottom - rect.top) as u32,
                    }
                    .within(bounds.size());
                    (area.width != 0 && area.height != 0).then_some(WindowTarget {
                        bounds: area,
                        area,
                        id: id.0 as usize,
                    })
                })
                .collect();
            let overlay = Overlay::new(
                frame.image.clone(),
                windows,
                Platform::Windows,
                self.settings.keymap(),
                modifier_snapshot.clone(),
                pointer,
                annotate.clone(),
            );
            let handle = Host::open(
                Kind::Overlay { frame: Some(frame) },
                bounds,
                overlay,
                move |host, command| {
                    with(|app| {
                        if let Err(error) = app.command(host, monitor, bounds, command) {
                            app.notify(&error.message());
                        }
                    });
                },
                || {
                    with(|app| {
                        if app.selection.borrow().is_some() {
                            app.cancel();
                        }
                    });
                },
            )?;
            selection.overlays.add(monitor, handle);
        }
        let active = selection.overlays.get(active);
        if let Some(window) = active.and_then(|overlay| overlay.window()) {
            unsafe {
                let _ = SetForegroundWindow(window);
            }
        }
        self.selection.replace(Some(selection));
        changed(&self.system);
        if let Some(recording) = self.captures.recording.borrow().running() {
            recording.raise();
        }
        self.hold_escape();
        Ok(())
    }

    fn command(
        &self,
        host: &Host<Overlay>,
        monitor: HMONITOR,
        bounds: PixelRect,
        command: Command,
    ) -> Result<()> {
        let selection = self.selection.borrow();
        let output = selection.as_ref().map(|open| open.overlays.output());
        drop(selection);
        let output = output.unwrap_or(Output::Copy);
        match command {
            Command::Commit { area, .. } if self.chooses_recording() => {
                self.open_stage(monitor, area)?;
            }
            Command::Commit {
                area,
                window: Some(id),
            } => self.take_window(monitor, area, HWND(id as _), output)?,
            Command::Commit { area, .. } => self.take_monitor(monitor, Some(area), output)?,
            Command::PreviousArea => self.take_previous(output)?,
            Command::TakeKeyboard => unsafe {
                if let Some(window) = host.window() {
                    let _ = SetForegroundWindow(window);
                    let _ = SetFocus(Some(window));
                }
            },
            Command::MovePointer(at) => unsafe {
                SetCursorPos(
                    bounds.x + at.x.round() as i32,
                    bounds.y + at.y.round() as i32,
                )?;
            },
            Command::Annotating => {
                if let Some(selection) = self.selection.borrow().as_ref() {
                    selection.overlays.rest(monitor);
                }
            }
            Command::Finish {
                area,
                drawn,
                output,
            } => {
                if let Some(frame) = self.frozen(monitor) {
                    let monitor = monitor.0 as isize;
                    self.captures.keep(monitor, frame, 1.0, area, drawn, output);
                }
            }
            Command::Remember(tools) => self.settings.remember(&tools),
        }
        Ok(())
    }

    fn take_monitor(
        &self,
        monitor: HMONITOR,
        area: Option<PixelRect>,
        output: Output,
    ) -> Result<()> {
        let frozen = self.frozen(monitor);
        self.clear();
        let frame = match frozen {
            Some(frame) => frame,
            None => capture::frames(Some(monitor))?.remove(0).image,
        };
        let area = area.unwrap_or_else(|| whole(frame.size));
        let (monitor, drawn) = (monitor.0 as isize, Drawn::default());
        self.captures.keep(monitor, frame, 1.0, area, drawn, output);
        Ok(())
    }

    /// Alone, with its shadow; else what the selection shows of it.
    fn take_window(
        &self,
        monitor: HMONITOR,
        area: PixelRect,
        window: HWND,
        output: Output,
    ) -> Result<()> {
        let device = self.selection.borrow().as_ref().and_then(|selection| {
            let mut frames = selection.frames.iter();
            let frame = frames.find(|frame| frame.monitor == monitor)?;
            // Without a texture the display is HDR, and a window by itself would lose its colours.
            frame.texture.as_ref().map(|_| frame.device.clone())
        });
        let Some(device) = device else {
            return self.take_monitor(monitor, Some(area), output);
        };
        let frozen = self.frozen(monitor);
        // First: with the keyboard back, its title bar is that of an active window again.
        self.cancel();
        let picture = capture::window::window(&device, window, host::scale_of(monitor)?);
        let (display, drawn) = (monitor.0 as isize, Drawn::default());
        match (picture, frozen) {
            (Ok(picture), _) => {
                self.captures.previous.set(Some((display, area)));
                let all = whole(picture.size);
                self.captures
                    .keep(display, picture, 1.0, all, drawn, output);
            }
            (Err(_), Some(frozen)) => {
                self.captures
                    .keep(display, frozen, 1.0, area, drawn, output);
            }
            (Err(error), None) => return Err(error),
        }
        Ok(())
    }

    fn frozen(&self, monitor: HMONITOR) -> Option<Image> {
        let selection = self.selection.borrow();
        let mut frames = selection.as_ref()?.frames.iter();
        let frame = frames.find(|frame| frame.monitor == monitor)?;
        Some(frame.image.clone())
    }

    /// Pressed while any window may have the keyboard.
    fn escape(&self) -> Result<()> {
        let selection = self.selection.borrow();
        let annotated = selection
            .as_ref()
            .and_then(|selection| selection.overlays.annotated());
        drop(selection);
        let Some(overlay) = annotated else {
            self.cancel();
            return Ok(());
        };
        let text = host::shared_drawing()?;
        overlay::escape(&overlay, &*text);
        Ok(())
    }

    fn hold_escape(&self) {
        let binding = Binding {
            key: Key::Escape,
            modifiers: Modifiers::default(),
        };
        let registered = hotkeys::register(self.window, ESCAPE, binding).is_ok();
        self.escape.set(registered);
    }

    fn clear(&self) {
        let covered = self.selection.borrow().is_some() || self.covers();
        self.cancel();
        if covered {
            capture::settle();
        }
    }

    fn cancel(&self) {
        unsafe {
            if self.escape.replace(false) {
                let _ = UnregisterHotKey(Some(self.window), ESCAPE);
            }
        }
        let stage = self.stage.take();
        drop(stage);
        let selection = self.selection.take();
        drop(selection);
        changed(&self.system);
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
            self.system.post(move || with(|app| app.present(dialog)));
        }
    }

    /// `false`: the session goes on, or ends only when the user insists.
    fn may_end_session(&self) -> bool {
        self.ending.set(true);
        // First: saving starts trims, and their answers cannot arrive in here.
        let may = self.captures.may_quit();
        self.ending.set(false);
        // In any case: who insists loses only the upload.
        self.captures.saved_all(QUIT_TIMEOUT) && may
    }

    /// After a change of the settings of Windows: maybe of the taskbar.
    fn retint(&self) -> Result<()> {
        let icons = tray_icons(unsafe { GetModuleHandleW(None)? }.into())?;
        let mut icon = self.icon.borrow_mut();
        let shown = self.icons.get().iter().position(|old| *old == icon.hIcon);
        icon.hIcon = icons[shown.unwrap_or(0)];
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &*icon) };
        for old in self.icons.replace(icons) {
            let _ = unsafe { DestroyIcon(old) };
        }
        Ok(())
    }

    fn show_status(&self, note: &str) {
        let mut icon = self.icon.borrow_mut();
        icon.szTip = [0; 128];
        let (shown, note) = match self.settings.updates.ready() {
            _ if !note.is_empty() => (1, note),
            Some(_) => (2, "(update ready)"),
            None => (0, ""),
        };
        write_wide(&mut icon.szTip, format!("{NAME} {note}").trim_end());
        icon.hIcon = self.icons.get()[shown];
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &*icon) };
    }

    pub(crate) fn notify(&self, message: &str) {
        notify(self.window, message);
    }

    pub(crate) fn fail(&self, what: &str, why: &str) {
        fail(self.window, what, why);
    }

    /// In a dialog while there is no tray icon, as when Explorer restarts.
    pub(crate) fn tell(&self, what: &'static str, why: String) {
        if !fail(self.window, what, &why) {
            self.present(Box::new(move |_| with(|app| app.insist(what, &why))));
        }
    }

    fn insist(&self, what: &str, why: &str) {
        self.asking.set(true);
        let (what, why) = (HSTRING::from(what), HSTRING::from(why));
        let (title, close) = (HSTRING::from(NAME), TDCBF_CLOSE_BUTTON);
        unsafe {
            let _ = SetForegroundWindow(self.window);
            let _ = TaskDialog(
                Some(self.window),
                None,
                &title,
                &what,
                &why,
                close,
                None,
                None,
            );
        }
        self.asking.set(false);
        self.present_waiting();
    }

    fn busy(&self) -> Option<Busy> {
        let choosing = self.selection.borrow().is_some() || self.stage.borrow().is_some();
        self.captures.busy(choosing, self.settings.unconfirmed())
    }

    fn update(&self) {
        let Some(ready) = self.settings.updates.ready() else {
            return;
        };
        if !ready.replaces() {
            ready.offer::<update::System>(&self.system);
        } else if self.busy().is_none()
            && self.captures.may_quit()
            && self.captures.saved_all(QUIT_TIMEOUT)
        {
            match ready.restart::<update::System>() {
                Ok(()) => unsafe { PostQuitMessage(0) },
                Err(error) => self.fail("Could not start the update.", &error.to_string()),
            }
        }
    }

    /// Under the dialog of Save As… after it: a question of ours needs it gone.
    pub(crate) fn quit(&self) -> Result<()> {
        if let Some(chooser) = &*self.chooser.borrow() {
            self.quits.set(true);
            return unsafe {
                PostMessageW(Some(chooser.GetWindow()?), WM_CLOSE, WPARAM(0), LPARAM(0))
            };
        }
        if self.captures.may_quit() && self.captures.saved_all(QUIT_TIMEOUT) {
            unsafe { PostQuitMessage(0) };
        }
        Ok(())
    }

    fn menu(&self) -> Result<()> {
        let placing = self.captures.is_placing();
        if self.asking.get() && !placing {
            return Ok(());
        }
        unsafe {
            let cursor = cursor()?;
            let menu = CreatePopupMenu()?;
            let recording = self.captures.recording.borrow().running().is_some();
            let area = self.captures.previous.get().is_some();
            let keymap = self.settings.keymap();
            let actions = MENU.concat();
            let settings = actions.len() + 1;
            let quit = settings + 1;
            let update = quit + 1;
            let discard = update + 1;
            let line = self.settings.updates.line(self.busy());
            let choose = || -> Result<usize> {
                let mut id = 0;
                let shown = if placing { &[][..] } else { &MENU[..] };
                if let Some((sizes, _)) = self.captures.glance().filter(|_| !placing) {
                    let library = actions.iter().position(|id| *id == "library.open");
                    let sizes = HSTRING::from(sizes.join(" · ☁ "));
                    AppendMenuW(menu, MF_STRING, library.map_or(0, |at| at + 1), &sizes)?;
                    AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
                }
                for (index, group) in shown.iter().enumerate() {
                    for action in group.iter().map(|id| Action::find(id)) {
                        id += 1;
                        let taken = self.settings.taken(action);
                        let mut title = action.menu_title(recording, taken);
                        if let Some(binding) = keymap.bindings(action).first() {
                            title += &format!("\t{}", binding.label(Platform::Windows));
                        }
                        let state = match action.is_enabled(area, || has_captures(&self.history)) {
                            true => MF_ENABLED,
                            false => MF_GRAYED,
                        };
                        AppendMenuW(menu, MF_STRING | state, id, &HSTRING::from(title))?;
                    }
                    if index == 0 && recording {
                        AppendMenuW(menu, MF_STRING, discard, &HSTRING::from(DISCARD))?;
                    }
                    AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
                }
                if let Some((title, enabled)) = line.as_ref().filter(|_| !placing) {
                    let state = if *enabled { MF_ENABLED } else { MF_GRAYED };
                    AppendMenuW(menu, MF_STRING | state, update, &HSTRING::from(title))?;
                }
                if !placing {
                    AppendMenuW(menu, MF_STRING, settings, w!("Settings…"))?;
                }
                AppendMenuW(menu, MF_STRING, quit, w!("Quit"))?;
                let foreground = GetForegroundWindow();
                let _ = SetForegroundWindow(self.window);
                // Stop is in this menu: open, it is of the recording itself.
                self.captures.recording.borrow().hold(true);
                let command = host::track_popup(self.window, menu, cursor);
                self.captures.recording.borrow().hold(false);
                if command != settings
                    && GetForegroundWindow() == self.window
                    && !foreground.is_invalid()
                {
                    let _ = SetForegroundWindow(foreground);
                }
                let _ = PostMessageW(Some(self.window), WM_NULL, WPARAM(0), LPARAM(0));
                Ok(command)
            };
            let command = choose();
            let destroyed = DestroyMenu(menu);
            let command: usize = command?;
            destroyed?;
            if command == quit {
                self.quit()?;
            } else if command == discard {
                papershot_core::recorder::discard(&self.captures);
            } else if command == update {
                self.update();
            } else if command == settings {
                self.preferences()?;
            } else if let Some(action) = command.checked_sub(1).and_then(|index| actions.get(index))
            {
                let begins = *action == "record.toggle" && !recording;
                if begins || action.starts_with("capture.") {
                    // The chosen line outlives the menu, and would be in the picture.
                    std::thread::sleep(crate::recorder::FADE);
                }
                self.run_action(Action::find(action))?;
            }
            Ok(())
        }
    }
}

/// Idle, during a recording and with an update ready, for the colour of the taskbar.
fn tray_icons(instance: HINSTANCE) -> Result<[HICON; 3]> {
    let mut light = 0u32;
    let mut size = size_of_val(&light) as u32;
    // Without the value Windows has only the dark taskbar.
    let _ = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        )
    };
    let first: usize = if light == 0 { 5 } else { 2 };
    let load = |id: usize| unsafe { LoadIconMetric(Some(instance), PCWSTR(id as _), LIM_SMALL) };
    Ok([load(first)?, load(first + 1)?, load(first + 2)?])
}

fn current_monitor() -> Result<HMONITOR> {
    Ok(unsafe { MonitorFromPoint(cursor()?, MONITOR_DEFAULTTONEAREST) })
}

fn cursor() -> Result<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point)? };
    Ok(point)
}

/// `false`: there is no tray icon to show it.
fn fail(window: HWND, what: &str, why: &str) -> bool {
    notify(window, &format!("{what}\n{why}"))
}

fn notify(window: HWND, message: &str) -> bool {
    eprintln!("{message}");
    let mut icon = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_WARNING,
        ..Default::default()
    };
    write_wide(&mut icon.szInfoTitle, NAME);
    write_wide(&mut icon.szInfo, message);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &icon) }.as_bool()
}

fn write_wide(dst: &mut [u16], text: &str) {
    let cap = dst.len() - 1;
    for (slot, unit) in dst[..cap].iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
    }
}

fn watchdog(window: HWND) -> Sender<()> {
    let (sender, receiver) = channel();
    let window = window.0 as isize;
    std::thread::spawn(move || {
        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            receiver.recv_timeout(Duration::from_secs(1))
        {
            let delivered = unsafe {
                SendMessageTimeoutW(
                    HWND(window as _),
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_BLOCK,
                    10_000,
                    None,
                )
            };
            if delivered.0 == 0
                && matches!(
                    receiver.try_recv(),
                    Err(std::sync::mpsc::TryRecvError::Empty)
                )
            {
                std::process::abort();
            }
        }
    });
    sender
}

fn window_bounds() -> Vec<(HWND, RECT)> {
    unsafe extern "system" fn visit(window: HWND, context: LPARAM) -> BOOL {
        unsafe {
            let mut process = 0;
            GetWindowThreadProcessId(window, Some(&mut process));
            let style = GetWindowLongW(window, GWL_EXSTYLE);
            // Of the own ones only those with a title row.
            if process == GetCurrentProcessId() && style & WS_EX_TOOLWINDOW.0 as i32 != 0
                || window == GetShellWindow()
                || !IsWindowVisible(window).as_bool()
                || IsIconic(window).as_bool()
                || style & WS_EX_TRANSPARENT.0 as i32 != 0
            {
                return true.into();
            }
            let mut cloaked = 0u32;
            let mut bounds = RECT::default();
            if DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                std::ptr::from_mut(&mut cloaked).cast(),
                4,
            )
            .is_ok()
                && cloaked == 0
                && DwmGetWindowAttribute(
                    window,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    std::ptr::from_mut(&mut bounds).cast(),
                    size_of::<RECT>() as u32,
                )
                .is_ok()
                && bounds.right > bounds.left
                && bounds.bottom > bounds.top
            {
                let windows = &mut *(context.0 as *mut Vec<(HWND, RECT)>);
                windows.push((window, bounds));
            }
            true.into()
        }
    }
    let mut windows = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(visit),
            LPARAM(std::ptr::from_mut(&mut windows) as isize),
        );
    }
    windows
}
