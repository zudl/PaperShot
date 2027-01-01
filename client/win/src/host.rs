mod input;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::mem::transmute;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use papershot_core::brand::NAME;
use papershot_core::canvas::{Color, Image};
use papershot_core::event::{Button, Event, Key, Modifiers, View};
use papershot_core::geometry::{PixelRect, Point, Rect, Size};
use papershot_core::surface::{Cursor, Effect, Menu, Surface, TextField, Window, caret_width};
use papershot_core::widgets::Theme;
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::UI::Controls::{
    EM_GETSEL, EM_REPLACESEL, EM_SETMARGINS, EM_SETSEL, SetWindowThemeAttribute, WM_MOUSELEAVE,
    WTA_NONCLIENT, WTA_OPTIONS, WTNCA_NODRAWCAPTION, WTNCA_NODRAWICON,
};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::{
    GetCurrentInputMessageSource, IMDT_MOUSE, IMDT_TOUCHPAD, INPUT_MESSAGE_SOURCE,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Error, HSTRING, Interface, PCSTR, PCWSTR, Result, w};

use crate::canvas::{CachedBitmap, Drawing, target_properties};
use crate::capture::{self, Capture};
use crate::exchange;
use input::Keyboard;

pub fn enable_per_monitor_dpi() -> Result<()> {
    unsafe {
        if AreDpiAwarenessContextsEqual(
            GetThreadDpiAwarenessContext(),
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
        .as_bool()
        {
            return Ok(());
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    }
}

thread_local! {
    /// Windows of captures, each with what had the keyboard before it.
    static BEFORE: RefCell<Vec<(HWND, HWND)>> = const { RefCell::new(Vec::new()) };
}

/// Not a window of a capture, but what was there before that one.
fn before() -> HWND {
    let front = unsafe { GetForegroundWindow() };
    BEFORE.with_borrow(|all| {
        let known = all.iter().find(|(window, _)| *window == front);
        known.map_or(front, |(_, before)| *before)
    })
}

/// Of a window of a capture that goes. Whoever got the keyboard meanwhile keeps it.
fn give_back(window: HWND) {
    let before = BEFORE.with_borrow(|all| Some(all.iter().find(|(known, _)| *known == window)?.1));
    unsafe {
        if let Some(before) = before
            && GetForegroundWindow() == window
            && IsWindowVisible(before).as_bool()
            && !IsIconic(before).as_bool()
        {
            let _ = SetForegroundWindow(before);
        }
    }
}

thread_local! {
    /// Windows share its graphics device. It takes tens of megabytes: gone with the last window.
    static DRAWING: RefCell<Weak<Drawing>> = const { RefCell::new(Weak::new()) };
}

pub(crate) fn shared_drawing() -> Result<Rc<Drawing>> {
    DRAWING.with_borrow_mut(|shared| {
        if let Some(drawing) = shared.upgrade() {
            return Ok(drawing);
        }
        let drawing = Rc::new(Drawing::new()?);
        *shared = Rc::downgrade(&drawing);
        Ok(drawing)
    })
}

pub struct UiThread(std::marker::PhantomData<Rc<()>>);

impl UiThread {
    pub fn new() -> Result<Self> {
        unsafe { OleInitialize(None)? };
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for UiThread {
    fn drop(&mut self) {
        // Released later, they would be released without COM.
        capture::forget_monitors();
        unsafe { OleUninitialize() };
    }
}

pub enum Kind<'a> {
    Overlay {
        /// What it shows: another device for it, or another copy on that device, takes long.
        frame: Option<&'a Capture>,
    },
    Panel {
        hidden: bool,
    },
    Window {
        title: &'a str,
        /// Logical, without the frame.
        smallest: Size,
    },
    FixedWindow {
        title: &'a str,
    },
    /// As `Window`; `quiet`: in front of the others, but the keyboard stays where it is.
    Capture {
        title: &'a str,
        smallest: Size,
        quiet: bool,
    },
    /// Beside this window and with it; never takes the keyboard.
    Tab(HWND),
}

pub(crate) const SHORTCUT_KEY: u32 = WM_APP + 1;
const FRAME: u32 = WM_APP + 3;

pub(crate) const FIXED_WINDOW_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 & !(WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0));

pub struct Host<S: Surface> {
    window: HWND,
    open: Weak<Open<S>>,
}

impl<S: Surface> Clone for Host<S> {
    fn clone(&self) -> Self {
        Self {
            window: self.window,
            open: self.open.clone(),
        }
    }
}

impl<S: Surface + 'static> Host<S> {
    pub fn open(
        kind: Kind<'_>,
        bounds: PixelRect,
        surface: S,
        command: impl Fn(&Self, S::Command) + 'static,
        closed: impl Fn() + 'static,
    ) -> Result<Self> {
        let decorated = matches!(
            kind,
            Kind::Window { .. } | Kind::FixedWindow { .. } | Kind::Capture { .. }
        );
        let state = Rc::new(Open {
            surface: RefCell::new(surface),
            command: Box::new(command),
            drawing: shared_drawing()?,
            target: RefCell::new(None),
            device: RefCell::new(match kind {
                Kind::Overlay { frame } => frame.map(|frame| frame.device.clone()),
                _ => None,
            }),
            frame: RefCell::new(match kind {
                Kind::Overlay { frame } => {
                    frame.and_then(|frame| Some((frame.image.clone(), frame.texture.clone()?)))
                }
                _ => None,
            }),
            bitmaps: RefCell::new(Vec::new()),
            closed: RefCell::new(Some(Box::new(closed))),
            view: Cell::new(None),
            focus: Cell::new(false),
            cursor: Cell::new(Cursor::Arrow),
            keyboard: RefCell::new(Keyboard::default()),
            nonactivating: matches!(kind, Kind::Panel { .. } | Kind::Tab(_)),
            fingers: Cell::default(),
            tab: Cell::default(),
            aside: Cell::default(),
            moved: RefCell::default(),
            double: Cell::default(),
            smallest: match kind {
                Kind::Window { smallest, .. } | Kind::Capture { smallest, .. } => smallest,
                _ => Size::default(),
            },
            decorated,
            buttons: Cell::new(0),
            pointer: Cell::new(Point::default()),
            inside: Cell::new(false),
            field: RefCell::new(None),
            suppress_char: Cell::new(false),
            timer: Cell::new(None),
            timer_id: Cell::new(0),
            animates: Cell::new(None),
            events: RefCell::new(VecDeque::new()),
            dispatching: Cell::new(false),
            alive: Cell::new(false),
            close_requested: Cell::new(false),
            unpainted: Cell::new(false),
        });
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            let class = HSTRING::from(format!("Shot.Surface.{:p}", window_proc::<S> as *const ()));
            let registered = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc::<S>),
                hInstance: instance,
                lpszClassName: PCWSTR(class.as_ptr()),
                style: CS_DBLCLKS,
                // The app icon in `icons.res`; tests have none.
                hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
                ..Default::default()
            });
            if registered == 0 {
                let error = Error::from_thread();
                if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                    return Err(error);
                }
            }
            let (ex, frame, show, title) = match kind {
                Kind::Window { title, .. } => (
                    WINDOW_EX_STYLE::default(),
                    WS_OVERLAPPEDWINDOW,
                    SW_SHOW,
                    title,
                ),
                Kind::Capture { title, quiet, .. } => (
                    WINDOW_EX_STYLE::default(),
                    WS_OVERLAPPEDWINDOW,
                    if quiet { SW_SHOWNOACTIVATE } else { SW_SHOW },
                    title,
                ),
                Kind::Tab(_) => (
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    WS_POPUP,
                    SW_SHOWNOACTIVATE,
                    NAME,
                ),
                Kind::FixedWindow { title } => (
                    WINDOW_EX_STYLE::default(),
                    FIXED_WINDOW_STYLE,
                    SW_SHOW,
                    title,
                ),
                Kind::Overlay { .. } => (
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    WS_POPUP,
                    SW_SHOWNOACTIVATE,
                    NAME,
                ),
                Kind::Panel { hidden } => (
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                    WS_POPUP,
                    if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE },
                    NAME,
                ),
            };
            let before = before();
            let window = CreateWindowExW(
                ex,
                &class,
                &HSTRING::from(title),
                frame | WS_CLIPCHILDREN,
                bounds.x,
                bounds.y,
                bounds.width as i32,
                bounds.height as i32,
                match kind {
                    // The system keeps it above its owner and destroys it with it.
                    Kind::Tab(owner) => Some(owner),
                    _ => None,
                },
                None,
                Some(instance),
                Some(std::ptr::from_ref(&state).cast()),
            )?;
            if matches!(kind, Kind::Capture { .. }) {
                BEFORE.with_borrow_mut(|all| all.push((window, before)));
                let bare = WTA_OPTIONS {
                    dwFlags: WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON,
                    dwMask: WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON,
                };
                let size = size_of_val(&bare) as u32;
                let _ =
                    SetWindowThemeAttribute(window, WTA_NONCLIENT, (&raw const bare).cast(), size);
            }
            if matches!(kind, Kind::Panel { .. }) {
                let round = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    window,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const round).cast(),
                    size_of_val(&round) as u32,
                );
            }
            state.alive.set(true);
            state.update_view(window);
            if state.alive.get() && !state.close_requested.get() {
                let _ = ShowWindow(window, show);
                if matches!(kind, Kind::Capture { quiet: true, .. }) {
                    in_front(window)?;
                }
            }
            Ok(Self {
                window,
                open: Rc::downgrade(&state),
            })
        }
    }

    /// `tab` is hidden and shown with the window; `moved` follows every new place or size.
    pub fn keep_beside(&self, tab: HWND, moved: impl Fn() + 'static) {
        if let Some(open) = self.open.upgrade() {
            open.tab.set(Some(tab));
            open.moved.replace(Some(Rc::new(moved)));
        }
    }

    fn set_aside(&self, aside: bool) -> bool {
        let open = self.open.upgrade();
        open.is_some_and(|open| open.aside.replace(aside))
    }

    fn show_tab(&self, how: SHOW_WINDOW_CMD) {
        if let Some(tab) = self.open.upgrade().and_then(|open| open.tab.get()) {
            let _ = unsafe { ShowWindow(tab, how) };
        }
    }

    pub fn window(&self) -> Option<HWND> {
        self.open
            .upgrade()
            .filter(|open| open.alive.get())
            .map(|_| self.window)
    }

    /// Without asking the surface.
    pub(crate) fn close(&self) {
        if let Some(window) = self.window() {
            if let Some(open) = self.open.upgrade() {
                open.close_requested.set(true);
            }
            unsafe { SendMessageW(window, WM_CLOSE, None, None) };
        }
    }

    pub fn update(&self, change: impl FnOnce(&mut S) -> Vec<Effect<S::Command>>) {
        if let Some(open) = self.open.upgrade().filter(|open| open.alive.get()) {
            let effects = change(&mut open.surface.borrow_mut());
            open.dispatch(self.window, Work::Effects(effects));
        }
    }
}

/// Above the others without the keyboard: a window of an inactive process gets there only this way.
fn in_front(window: HWND) -> Result<()> {
    for place in [HWND_TOPMOST, HWND_NOTOPMOST] {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe { SetWindowPos(window, Some(place), 0, 0, 0, 0, flags)? };
    }
    Ok(())
}

impl<S: Surface + 'static> Window<S> for Host<S> {
    fn update(&self, change: impl FnOnce(&mut S) -> Vec<Effect<S::Command>>) {
        self.update(change);
    }

    fn show(&self) {
        if let Some(window) = self.window() {
            self.show_tab(SW_SHOWNOACTIVATE);
            self.set_aside(false);
            unsafe {
                let how = if IsIconic(window).as_bool() {
                    SW_RESTORE
                } else {
                    SW_SHOW
                };
                let _ = ShowWindow(window, how);
                if !SetForegroundWindow(window).as_bool() {
                    let _ = in_front(window);
                }
            }
        }
    }

    fn bring_back(&self) {
        if let Some(window) = self.window() {
            self.show_tab(SW_SHOWNOACTIVATE);
            let hidden = self.set_aside(false);
            if !unsafe { IsWindowVisible(window) }.as_bool() {
                let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
                if !hidden {
                    // After `leave` another window took its place, and would cover why it is back.
                    let _ = in_front(window);
                }
            }
        }
    }

    fn hide(&self) {
        if let Some(window) = self.window() {
            self.show_tab(SW_HIDE);
            self.set_aside(true);
            let _ = unsafe { ShowWindow(window, SW_HIDE) };
        }
    }

    fn leave(&self) {
        if let Some(window) = self.window() {
            give_back(window);
        }
        self.hide();
        self.set_aside(false);
    }

    fn close(&self) {
        self.close();
    }

    fn is_open(&self) -> bool {
        self.window().is_some()
    }
}

struct NativeField {
    window: HWND,
    config: TextField,
    font: HFONT,
}

impl Drop for NativeField {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.window);
            let _ = DeleteObject(self.font.into());
        }
    }
}

type OnCommand<S> = Box<dyn Fn(&Host<S>, <S as Surface>::Command)>;

enum Work<S: Surface> {
    Event(Event),
    Effects(Vec<Effect<S::Command>>),
    Popup(Menu),
    Close,
}

struct PaintTarget {
    chain: IDXGISwapChain1,
    size: D2D_SIZE_U,
    target: ID2D1RenderTarget,
}

struct Open<S: Surface> {
    surface: RefCell<S>,
    command: OnCommand<S>,
    drawing: Rc<Drawing>,
    target: RefCell<Option<PaintTarget>>,
    device: RefCell<Option<ID3D11Device>>,
    frame: RefCell<Option<(Image, ID3D11Texture2D)>>,
    bitmaps: RefCell<Vec<CachedBitmap>>,
    closed: RefCell<Option<Box<dyn Fn()>>>,
    view: Cell<Option<View>>,
    focus: Cell<bool>,
    cursor: Cell<Cursor>,
    keyboard: RefCell<Keyboard>,
    nonactivating: bool,
    /// When two fingers moved last, as the time of a message.
    fingers: Cell<Option<u32>>,
    tab: Cell<Option<HWND>>,
    /// Hidden only for a drag.
    aside: Cell<bool>,
    moved: RefCell<Option<Rc<dyn Fn()>>>,
    double: Cell<bool>,
    smallest: Size,
    decorated: bool,
    buttons: Cell<u8>,
    pointer: Cell<Point>,
    inside: Cell<bool>,
    field: RefCell<Option<NativeField>>,
    suppress_char: Cell<bool>,
    timer: Cell<Option<usize>>,
    timer_id: Cell<usize>,
    /// The last picture of a movement; the next follows its paint.
    animates: Cell<Option<Instant>>,
    events: RefCell<VecDeque<Work<S>>>,
    dispatching: Cell<bool>,
    alive: Cell<bool>,
    close_requested: Cell<bool>,
    unpainted: Cell<bool>,
}

impl<S: Surface + 'static> Open<S> {
    fn emit(self: &Rc<Self>, window: HWND, event: Event) {
        self.dispatch(window, Work::Event(event));
    }

    fn dispatch(self: &Rc<Self>, window: HWND, work: Work<S>) {
        if !self.alive.get() {
            return;
        }
        self.events.borrow_mut().push_back(work);
        if self.dispatching.replace(true) {
            return;
        }
        while self.alive.get() {
            let work = self.events.borrow_mut().pop_front();
            let Some(work) = work else { break };
            let effects = match work {
                Work::Event(event) => self.surface.borrow_mut().event(&event, &*self.drawing),
                Work::Effects(effects) => effects,
                Work::Popup(menu) => {
                    // TrackPopupMenu pumps messages before queued surface events can run.
                    let _ = unsafe { UpdateWindow(window) };
                    let selection = popup(window, menu, self.nonactivating);
                    self.emit(
                        window,
                        Event::Menu(selection.as_ref().copied().unwrap_or(None)),
                    );
                    if let Err(error) = selection {
                        report(error);
                    }
                    continue;
                }
                Work::Close => self.surface.borrow_mut().close(&*self.drawing),
            };
            for effect in effects {
                if !self.alive.get() {
                    break;
                }
                let copying = matches!(effect, Effect::Copy(_));
                if let Err(error) = self.effect(window, effect) {
                    report(error);
                    if copying {
                        self.emit(window, Event::CopyFailed);
                        break;
                    }
                }
            }
        }
        self.dispatching.set(false);
    }

    fn effect(self: &Rc<Self>, window: HWND, effect: Effect<S::Command>) -> Result<()> {
        unsafe {
            match effect {
                Effect::Redraw(rect) => {
                    let _ = InvalidateRect(Some(window), Some(&pixel_bounds(rect)), false);
                }
                Effect::Close => {
                    PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0))?;
                    self.close_requested.set(true);
                }
                Effect::Cursor(cursor) => {
                    self.cursor.set(cursor);
                    if self.inside.get() || self.buttons.get() != 0 {
                        self.apply_cursor()?;
                    }
                }
                Effect::EditText(field) => self.edit(window, field)?,
                Effect::Menu(menu) => {
                    let mut events = self.events.borrow_mut();
                    events.push_front(Work::Popup(menu));
                    events.push_front(Work::Event(Event::PointerLeave));
                }
                Effect::WakeAfter(delay) => {
                    if let Some(id) = self.timer.take() {
                        let _ = KillTimer(Some(window), id);
                    }
                    let id = self.timer_id.get().wrapping_add(1).max(1);
                    self.timer_id.set(id);
                    let interval =
                        (delay.as_nanos().div_ceil(1_000_000)).min(u128::from(USER_TIMER_MAXIMUM));
                    if SetTimer(Some(window), id, interval as u32, None) == 0 {
                        return Err(Error::from_thread());
                    }
                    self.timer.set(Some(id));
                }
                // A hidden window gets no paint, and with it no next frame.
                Effect::Animate if !animations() || !IsWindowVisible(window).as_bool() => {
                    self.emit(window, Event::Frame(Duration::MAX));
                }
                Effect::Animate => {
                    if self.animates.get().is_none() {
                        self.animates.set(Some(Instant::now()));
                    }
                }
                Effect::Copy(clip) => exchange::copy(window, clip)?,
                Effect::StartDrag(paths) => {
                    let dropped = exchange::drag(&paths);
                    self.emit(
                        window,
                        Event::DragEnd {
                            dropped: dropped.as_ref().is_ok_and(|d| *d),
                        },
                    );
                    dropped?;
                }
                Effect::MoveWindow => {
                    let mut at = POINT::default();
                    GetCursorPos(&mut at)?;
                    // The system takes the button from here on.
                    ReleaseCapture()?;
                    let press = if self.double.get() {
                        WM_NCLBUTTONDBLCLK
                    } else {
                        WM_NCLBUTTONDOWN
                    };
                    let at = LPARAM(((at.y & 0xffff) << 16 | at.x & 0xffff) as isize);
                    PostMessageW(Some(window), press, WPARAM(HTCAPTION as usize), at)?;
                }
                Effect::Title(title) => SetWindowTextW(window, &HSTRING::from(title))?,
                Effect::Command(command) => (self.command)(
                    &Host {
                        window,
                        open: Rc::downgrade(self),
                    },
                    command,
                ),
            }
        }
        Ok(())
    }

    fn update_view(self: &Rc<Self>, window: HWND) {
        let mut area = RECT::default();
        if unsafe { GetClientRect(window, &mut area) }.is_err() {
            return;
        }
        let dpi = unsafe { GetDpiForWindow(window) };
        if dpi == 0 || area.right == 0 || area.bottom == 0 {
            return;
        }
        let scale = f64::from(dpi) / 96.0;
        let view = View {
            size: Size {
                width: f64::from(area.right),
                height: f64::from(area.bottom),
            },
            scale,
            dark: dark_mode(),
        };
        let previous = self.view.replace(Some(view));
        if self.decorated && previous.is_none_or(|previous| previous.dark != view.dark) {
            let dark = i32::from(view.dark);
            let Color { r, g, b, .. } = Theme::new(view).bar_top();
            let caption = u32::from_le_bytes([r, g, b, 0]);
            unsafe {
                // Windows 11: one ground with the row below it.
                let _ = DwmSetWindowAttribute(
                    window,
                    DWMWA_CAPTION_COLOR,
                    (&raw const caption).cast(),
                    size_of_val(&caption) as u32,
                );
                let _ = DwmSetWindowAttribute(
                    window,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&raw const dark).cast(),
                    size_of_val(&dark) as u32,
                );
            }
        }
        if previous != Some(view) {
            self.emit(window, Event::View(view));
            let _ = unsafe { InvalidateRect(Some(window), None, false) };
        }
    }

    fn paint(&self, window: HWND) -> Result<()> {
        let Some(view) = self.view.get() else {
            return Ok(());
        };
        let mut area = RECT::default();
        unsafe { GetClientRect(window, &mut area)? };
        let size = D2D_SIZE_U {
            width: area.right as u32,
            height: area.bottom as u32,
        };
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        self.draw(window, view, size).or_else(|_| {
            // A lost device stays lost, and nobody asks for another paint.
            self.target.take();
            self.bitmaps.take();
            self.device.take();
            self.frame.take();
            self.draw(window, view, size)
        })
    }

    fn draw(&self, window: HWND, view: View, size: D2D_SIZE_U) -> Result<()> {
        let mut slot = self.target.borrow_mut();
        let mut bitmaps = self.bitmaps.borrow_mut();
        if slot.as_ref().is_none_or(|target| target.size != size) {
            bitmaps.clear();
            let chain = slot.take().map(|old| old.chain);
            let made = slot.insert(self.target(window, chain, size)?);
            if let Some((image, texture)) = self.frame.borrow().as_ref() {
                bitmaps.extend(CachedBitmap::shared(&made.target, image, texture).ok());
            }
        }
        let PaintTarget { chain, target, .. } = slot.as_ref().expect("made above");
        // The corners the system rounds off show it.
        let ground = Theme::new(view).panel;
        self.drawing
            .paint(target, &mut bitmaps, Some(ground), |canvas| {
                self.surface.borrow_mut().paint(canvas);
            })?;
        // A movement goes at the pace of the display.
        let wait = u32::from(self.animates.get().is_some());
        unsafe { chain.Present(wait, DXGI_PRESENT(0)).ok() }
    }

    fn target(
        &self,
        window: HWND,
        chain: Option<IDXGISwapChain1>,
        size: D2D_SIZE_U,
    ) -> Result<PaintTarget> {
        let mut device = self.device.borrow_mut();
        let device = match device.as_ref() {
            Some(device) => device,
            None => device.insert(self.drawing.device()?),
        };
        unsafe {
            let chain = if let Some(chain) = chain {
                let context = device.GetImmediateContext()?;
                context.ClearState();
                context.Flush();
                chain.ResizeBuffers(
                    0,
                    size.width,
                    size.height,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                chain
            } else {
                let factory: IDXGIFactory2 =
                    device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                factory.CreateSwapChainForHwnd(
                    device,
                    window,
                    &DXGI_SWAP_CHAIN_DESC1 {
                        Width: size.width,
                        Height: size.height,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        // The older effects, and with them `ID2D1HwndRenderTarget`, can show nothing:
                        // the system takes a visible window for a covered one.
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        ..Default::default()
                    },
                    None,
                    None,
                )?
            };
            let surface: IDXGISurface = chain.GetBuffer(0)?;
            let target = self
                .drawing
                .d2d
                .CreateDxgiSurfaceRenderTarget(&surface, &target_properties())?;
            Ok(PaintTarget {
                chain,
                size,
                target,
            })
        }
    }
    fn edit(&self, window: HWND, config: Option<TextField>) -> Result<()> {
        let mut field = self.field.borrow_mut().take();
        unsafe {
            let Some(config) = config else {
                if let Some(field) = field {
                    if GetFocus() == field.window {
                        let _ = SetFocus(Some(window));
                    }
                    drop(field);
                }
                return Ok(());
            };
            let rect = pixel_bounds(config.rect);
            let opening = field.is_none();
            if let Some(old) = &field
                && old.config.multiline != config.multiline
            {
                let text = text_of(old.window);
                drop(field.take());
                field = Some(new_field::<S>(window, &config, &text)?);
            }
            if field.is_none() {
                field = Some(new_field::<S>(window, &config, &config.text)?);
            }
            let mut field = field.expect("created native field");
            let had_focus = GetFocus() == field.window;
            if field.font.is_invalid() || field.config.font != config.font {
                let font = CreateFontW(
                    -(config.font.size.round() as i32),
                    0,
                    0,
                    0,
                    (if config.font.bold { FW_BOLD } else { FW_NORMAL }).0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    DEFAULT_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                SendMessageW(
                    field.window,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
                let _ = DeleteObject(field.font.into());
                field.font = font;
            }
            let multiline = config.multiline;
            let recoloured = field.config.color != config.color;
            field.config = config;
            let edit = field.window;
            if recoloured {
                let _ = InvalidateRect(Some(edit), None, true);
            }
            *self.field.borrow_mut() = Some(field);
            SetWindowPos(
                edit,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            if opening && !multiline {
                select_all(edit);
            }
            if opening || !had_focus && GetActiveWindow() == window {
                let _ = SetFocus(Some(edit));
            }
        }
        Ok(())
    }

    fn apply_cursor(&self) -> Result<()> {
        let id = match self.cursor.get() {
            Cursor::Arrow => IDC_ARROW,
            Cursor::Crosshair => IDC_CROSS,
            Cursor::Move | Cursor::Moving => IDC_SIZEALL,
            Cursor::Text => IDC_IBEAM,
            Cursor::ResizeHorizontal => IDC_SIZEWE,
            Cursor::ResizeVertical => IDC_SIZENS,
            Cursor::ResizeFalling => IDC_SIZENWSE,
            Cursor::ResizeRising => IDC_SIZENESW,
        };
        unsafe { SetCursor(Some(LoadCursorW(None, id)?)) };
        Ok(())
    }

    fn focus(self: &Rc<Self>, window: HWND, focus: bool) {
        if self.focus.replace(focus) != focus {
            if !focus {
                self.keyboard.replace(Keyboard::default());
            }
            self.emit(window, Event::Focus(focus));
        }
    }

    fn release_buttons(self: &Rc<Self>, window: HWND) {
        let held = self.buttons.replace(0);
        let at = self.pointer.get();
        let modifiers = self.keyboard.borrow().modifiers();
        for (button, bit) in [(Button::Primary, 1), (Button::Secondary, 2)] {
            if held & bit != 0 {
                self.emit(
                    window,
                    Event::PointerUp {
                        at,
                        button,
                        modifiers,
                    },
                );
            }
        }
    }

    fn track_pointer(&self, window: HWND) {
        if !self.inside.replace(true) {
            unsafe {
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    dwHoverTime: 0,
                });
            }
        }
    }

    fn pointer_event(self: &Rc<Self>, window: HWND, message: u32, bits: LPARAM) {
        let at = pixel_point(signed_point(bits));
        self.pointer.set(at);
        let modifiers = self.keyboard.borrow().modifiers();
        unsafe {
            match message {
                WM_MOUSEMOVE => {
                    self.track_pointer(window);
                    self.emit(window, Event::PointerMove { at, modifiers });
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
                    self.track_pointer(window);
                    let (button, bit) = mouse_button(message);
                    self.buttons.set(self.buttons.get() | bit);
                    SetCapture(window);
                    let double = matches!(message, WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK);
                    self.double.set(double);
                    let clicks = if double { 2 } else { 1 };
                    self.emit(
                        window,
                        Event::PointerDown {
                            at,
                            button,
                            clicks,
                            modifiers,
                        },
                    );
                }
                WM_LBUTTONUP | WM_RBUTTONUP => {
                    let (button, bit) = mouse_button(message);
                    if self.buttons.get() & bit != 0 {
                        self.buttons.set(self.buttons.get() & !bit);
                        if self.buttons.get() == 0 {
                            let _ = ReleaseCapture();
                        }
                        self.emit(
                            window,
                            Event::PointerUp {
                                at,
                                button,
                                modifiers,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

unsafe extern "system" fn window_proc<S: Surface + 'static>(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(lparam.0 as *const CREATESTRUCTW);
            let state = &*create.lpCreateParams.cast::<Rc<Open<S>>>();
            SetWindowLongPtrW(
                window,
                GWLP_USERDATA,
                Rc::into_raw(Rc::clone(state)) as isize,
            );
        }
        let Some(state) = state::<S>(window) else {
            return DefWindowProcW(window, message, wparam, lparam);
        };
        if message == WM_NCDESTROY {
            BEFORE.with_borrow_mut(|all| all.retain(|(known, _)| *known != window));
            let was_alive = state.alive.replace(false);
            let pointer = SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            drop(Rc::from_raw(pointer as *const Open<S>));
            let closed = state.closed.borrow_mut().take();
            if was_alive && let Some(closed) = closed {
                closed();
            }
        }
        if !state.alive.get() {
            return DefWindowProcW(window, message, wparam, lparam);
        }
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                if !dc.is_invalid() {
                    let error = state.paint(window).err();
                    let told = state.unpainted.replace(error.is_some());
                    if let Some(error) = error.filter(|_| !told) {
                        // Else it would go on taking the input unseen.
                        let gone = !state.decorated;
                        if gone {
                            state.close_requested.set(true);
                            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        let why = error.message();
                        crate::app::with(|app| app.paint_failed(gone, &why));
                    }
                    let _ = EndPaint(window, &paint);
                    if state.animates.get().is_some() {
                        let _ = PostMessageW(Some(window), FRAME, WPARAM(0), LPARAM(0));
                    }
                }
            }
            FRAME => {
                if let Some(last) = state.animates.take() {
                    // A late picture does not skip the movement.
                    let passed = last.elapsed().min(Duration::from_millis(50));
                    state.emit(window, Event::Frame(passed));
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_SIZE | WM_MOVE | WM_THEMECHANGED | WM_SETTINGCHANGE => {
                state.update_view(window);
                let moved = state.moved.borrow().clone();
                if let Some(moved) = moved {
                    moved();
                }
            }
            // Also after a reset of the graphics driver.
            WM_DISPLAYCHANGE => {
                let _ = InvalidateRect(Some(window), None, false);
            }
            WM_DPICHANGED => {
                let rect = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    window,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                state.update_view(window);
            }
            WM_ACTIVATE => {
                let result = DefWindowProcW(window, message, wparam, lparam);
                let active = wparam.0 & 0xffff != WA_INACTIVE as usize;
                state.focus(window, active);
                if active && state.alive.get() {
                    let edit = state.field.borrow().as_ref().map(|field| field.window);
                    if let Some(edit) = edit {
                        let _ = SetFocus(Some(edit));
                    }
                }
                return result;
            }
            WM_CLOSE => {
                state.focus(window, false);
                if state.close_requested.get() {
                    give_back(window);
                    let _ = DestroyWindow(window);
                } else {
                    state.dispatch(window, Work::Close);
                }
            }
            WM_GETMINMAXINFO if state.smallest != Size::default() => {
                let scale = f64::from(GetDpiForWindow(window)) / 96.0;
                if let Ok((width, height)) = outer_size(state.smallest, WS_OVERLAPPEDWINDOW, scale)
                {
                    let info = &mut *(lparam.0 as *mut MINMAXINFO);
                    info.ptMinTrackSize = POINT {
                        x: width,
                        y: height,
                    };
                }
            }
            WM_SETCURSOR if lparam.0 & 0xffff == HTCLIENT as isize => {
                let _ = state.apply_cursor();
                return LRESULT(1);
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN
            | WM_RBUTTONUP | WM_RBUTTONDBLCLK => state.pointer_event(window, message, lparam),
            WM_MOUSELEAVE => {
                state.inside.set(false);
                if state.nonactivating && state.buttons.get() != 0 {
                    let mut at = POINT::default();
                    if GetCursorPos(&mut at).is_ok() && ScreenToClient(window, &mut at).as_bool() {
                        state.pointer.set(pixel_point(at));
                    }
                    state.release_buttons(window);
                    if GetCapture() == window {
                        let _ = ReleaseCapture();
                    }
                }
                state.emit(window, Event::PointerLeave);
            }
            WM_CAPTURECHANGED => state.release_buttons(window),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut at = signed_point(lparam);
                if ScreenToClient(window, &mut at).as_bool() {
                    let scale = state.view.get().map_or(1.0, |view| view.scale);
                    let turned = i32::from((wparam.0 >> 16) as i16);
                    let turns = f64::from(turned) / f64::from(WHEEL_DELTA);
                    let distance = turns * 40.0 * scale;
                    // Whole notches are of a wheel, but in a move of two fingers by chance.
                    let whole = turned % WHEEL_DELTA as i32 == 0;
                    let now = GetMessageTime() as u32;
                    if !whole {
                        state.fingers.set(Some(now));
                    }
                    let moving = |last: u32| now.wrapping_sub(last) < 500;
                    let mut modifiers = state.keyboard.borrow().modifiers();
                    // A pinch has it only here.
                    modifiers.control |= wparam.0 & MK_CONTROL.0 as usize != 0;
                    let mut source = INPUT_MESSAGE_SOURCE::default();
                    let _ = GetCurrentInputMessageSource(&mut source);
                    let wheel = message == WM_MOUSEWHEEL
                        && match source.deviceType {
                            IMDT_MOUSE => true,
                            IMDT_TOUCHPAD => false,
                            _ => {
                                whole
                                    && !modifiers.control
                                    && !state.fingers.get().is_some_and(moving)
                            }
                        };
                    let delta = if message == WM_MOUSEWHEEL {
                        Point::new(0.0, distance)
                    } else {
                        Point::new(-distance, 0.0)
                    };
                    state.emit(
                        window,
                        Event::Scroll {
                            at: pixel_point(at),
                            delta,
                            modifiers,
                            notches: wheel.then_some(turns),
                        },
                    );
                }
            }
            SHORTCUT_KEY if GetForegroundWindow() == window => {
                let event =
                    state
                        .keyboard
                        .borrow_mut()
                        .key(WM_KEYDOWN, WPARAM(wparam.0 & 0xffff), lparam);
                if let Some(Event::KeyDown {
                    key, repeat, sign, ..
                }) = event
                {
                    let flags = HOT_KEY_MODIFIERS((wparam.0 >> 16) as u32);
                    let modifiers = Modifiers {
                        control: flags.contains(MOD_CONTROL),
                        alt: flags.contains(MOD_ALT),
                        shift: flags.contains(MOD_SHIFT),
                        meta: flags.contains(MOD_WIN),
                    };
                    state.emit(
                        window,
                        Event::KeyDown {
                            key,
                            repeat,
                            modifiers,
                            sign,
                        },
                    );
                }
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                let event = state.keyboard.borrow_mut().key(message, wparam, lparam);
                if let Some(event) = event {
                    if state.decorated && closes(&event) {
                        let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    state.emit(window, event);
                }
                if message == WM_SYSKEYDOWN && wparam.0 == usize::from(VK_F4.0) {
                    return DefWindowProcW(window, message, wparam, lparam);
                }
            }
            WM_SYSCHAR => {}
            // `Alt` alone, from the text field too: it would take the keyboard for a menu.
            WM_SYSCOMMAND if wparam.0 & 0xfff0 == SC_KEYMENU as usize && lparam.0 == 0 => {}
            WM_COMMAND if (wparam.0 >> 16) & 0xffff == EN_CHANGE as usize => {
                let field = state.field.borrow().as_ref().map(|field| field.window);
                if let Some(field) = field
                    && field.0 as isize == lparam.0
                {
                    state.emit(window, Event::Text(text_of(field)));
                }
            }
            WM_CTLCOLOREDIT => {
                if let Ok(field) = state.field.try_borrow()
                    && let Some(field) = field.as_ref()
                {
                    let Color { r, g, b, a } = field.config.color;
                    let dc = HDC(wparam.0 as _);
                    let color = if state.view.get().is_some_and(|view| view.dark) {
                        COLOR_WINDOWTEXT
                    } else {
                        COLOR_WINDOW
                    };
                    let ground = GetSysColor(color);
                    // GDI text has no alpha.
                    let [under_r, under_g, under_b, _] = ground.to_le_bytes();
                    let mix = |ink: u8, under: u8| {
                        let (ink, under, a) = (u32::from(ink), u32::from(under), u32::from(a));
                        ((ink * a + under * (255 - a)) / 255) as u8
                    };
                    let ink = [mix(r, under_r), mix(g, under_g), mix(b, under_b), 0];
                    SetTextColor(
                        dc,
                        windows::Win32::Foundation::COLORREF(u32::from_le_bytes(ink)),
                    );
                    SetBkColor(dc, windows::Win32::Foundation::COLORREF(ground));
                    return LRESULT(GetSysColorBrush(color).0 as isize);
                }
                return DefWindowProcW(window, message, wparam, lparam);
            }
            WM_TIMER if state.timer.get() == Some(wparam.0) => {
                state.timer.set(None);
                let _ = KillTimer(Some(window), wparam.0);
                state.emit(window, Event::Wake);
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        LRESULT(0)
    }
}

fn closes(event: &Event) -> bool {
    let control = Modifiers {
        control: true,
        ..Default::default()
    };
    matches!(event, Event::KeyDown { key: Key::KeyW, repeat: false, modifiers, .. } if *modifiers == control)
}

unsafe fn state<S: Surface>(window: HWND) -> Option<Rc<Open<S>>> {
    unsafe {
        let state = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Open<S>;
        if state.is_null() {
            return None;
        }
        Rc::increment_strong_count(state);
        Some(Rc::from_raw(state))
    }
}

unsafe fn new_field<S: Surface + 'static>(
    parent: HWND,
    config: &TextField,
    text: &str,
) -> Result<NativeField> {
    unsafe {
        let style = if config.multiline {
            ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN
        } else {
            ES_AUTOHSCROLL
        };
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            &HSTRING::from(text.replace("\r\n", "\n").replace('\n', "\r\n")),
            WS_CHILD | WINDOW_STYLE(style as u32),
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            None,
            None,
        )?;
        let field = NativeField {
            window,
            config: config.clone(),
            font: HFONT::default(),
        };
        SetWindowSubclass(window, Some(edit_proc::<S>), 0, parent.0 as usize).ok()?;
        Ok(field)
    }
}

unsafe extern "system" fn edit_proc<S: Surface + 'static>(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    parent: usize,
) -> LRESULT {
    unsafe {
        let parent = HWND(parent as _);
        if let Some(state) = state::<S>(parent) {
            if matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP) {
                if matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    state.suppress_char.set(false);
                }
                if wparam.0 == usize::from(VK_PROCESSKEY.0) {
                    return DefSubclassProc(window, message, wparam, lparam);
                }
                let event = state.keyboard.borrow_mut().key(message, wparam, lparam);
                if let Some(Event::KeyDown { key, modifiers, .. }) = &event {
                    if modifiers.control && !modifiers.alt && !modifiers.meta {
                        if *key == Key::Backspace {
                            state.suppress_char.set(true);
                            delete_previous_word(window);
                            return LRESULT(0);
                        }
                        if *key == Key::KeyA {
                            state.suppress_char.set(true);
                            select_all(window);
                            return LRESULT(0);
                        }
                        let native = match key {
                            Key::KeyV | Key::ArrowLeft | Key::ArrowRight => true,
                            Key::KeyX | Key::KeyC => {
                                let (start, end) = text_selection(window);
                                start != end
                            }
                            _ => false,
                        };
                        if native {
                            return DefSubclassProc(window, message, wparam, lparam);
                        }
                    }
                    let multiline = state
                        .field
                        .borrow()
                        .as_ref()
                        .is_some_and(|field| field.config.multiline);
                    let forward = modifiers.control
                        || modifiers.alt
                        || modifiers.meta
                        || *key == Key::Escape
                        || matches!(key, Key::Enter | Key::NumpadEnter) && !modifiers.shift
                        || !multiline && matches!(key, Key::Tab | Key::ArrowUp | Key::ArrowDown);
                    if state.decorated && event.as_ref().is_some_and(closes) {
                        state.suppress_char.set(true);
                        let _ = PostMessageW(Some(parent), WM_CLOSE, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    if forward {
                        state.suppress_char.set(true);
                        state.emit(parent, event.expect("matched key"));
                        if message != WM_SYSKEYDOWN || wparam.0 != usize::from(VK_F4.0) {
                            return LRESULT(0);
                        }
                    }
                } else if let Some(Event::Modifiers(_)) = event {
                    state.emit(parent, event.expect("matched modifiers"));
                }
            } else if matches!(message, WM_CHAR | WM_SYSCHAR) && state.suppress_char.replace(false)
            {
                return LRESULT(0);
            }
            if matches!(message, WM_SETFOCUS | WM_SETFONT) {
                let result = DefSubclassProc(window, message, wparam, lparam);
                let multiline = GetWindowLongW(window, GWL_STYLE) & ES_MULTILINE != 0;
                if message == WM_SETFONT && multiline {
                    // Those of the font would put the typed text beside the place of the painted one.
                    let sides = WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize);
                    SendMessageW(window, EM_SETMARGINS, Some(sides), Some(LPARAM(0)));
                }
                if GetFocus() == window {
                    widen_caret(window, state.view.get().map_or(1.0, |view| view.scale));
                }
                return result;
            }
        }
        DefSubclassProc(window, message, wparam, lparam)
    }
}

/// The field makes its own, one pixel wide. The caret inverts what is under it, and the background
/// of the field is plain: it is seen in both themes.
fn widen_caret(edit: HWND, scale: f64) {
    unsafe {
        let mut line = RECT::default();
        let mut at = POINT::default();
        let dc = GetDC(Some(edit));
        let font = SendMessageW(edit, WM_GETFONT, None, None);
        let old = SelectObject(dc, HGDIOBJ(font.0 as _));
        DrawTextW(dc, &mut [u16::from(b'|')], &mut line, DT_CALCRECT);
        SelectObject(dc, old);
        ReleaseDC(Some(edit), dc);
        let height = line.bottom - line.top;
        let width = caret_width(height.into(), scale).round() as i32;
        if GetCaretPos(&mut at).is_ok() && CreateCaret(edit, None, width, height).is_ok() {
            let _ = SetCaretPos(at.x, at.y);
            let _ = ShowCaret(Some(edit));
        }
    }
}

/// The field does it itself only with version 6 of the common controls.
fn select_all(window: HWND) {
    unsafe { SendMessageW(window, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1))) };
}

fn text_selection(window: HWND) -> (u32, u32) {
    let (mut start, mut end) = (0, 0);
    unsafe {
        SendMessageW(
            window,
            EM_GETSEL,
            Some(WPARAM(std::ptr::from_mut(&mut start) as usize)),
            Some(LPARAM(std::ptr::from_mut(&mut end) as isize)),
        );
    }
    (start, end)
}

fn delete_previous_word(window: HWND) {
    unsafe {
        let (start, end) = text_selection(window);
        if start == end {
            let mut text = vec![0; GetWindowTextLengthW(window).max(0) as usize + 1];
            let length = GetWindowTextW(window, &mut text).max(0) as usize;
            let mut prefix = text[..length.min(start as usize)]
                .iter()
                .rev()
                .copied()
                .peekable();
            let whitespace =
                |unit| char::from_u32(u32::from(unit)).is_some_and(char::is_whitespace);
            let word = |unit| {
                char::from_u32(u32::from(unit)).is_none_or(|c| c.is_alphanumeric() || c == '_')
            };
            let mut count = 0;
            while prefix.next_if(|unit| whitespace(*unit)).is_some() {
                count += 1;
            }
            if let Some(unit) = prefix.next() {
                count += 1;
                while prefix
                    .next_if(|next| !whitespace(*next) && word(*next) == word(unit))
                    .is_some()
                {
                    count += 1;
                }
            }
            SendMessageW(
                window,
                EM_SETSEL,
                Some(WPARAM(start as usize - count)),
                Some(LPARAM(end as isize)),
            );
        }
        SendMessageW(
            window,
            EM_REPLACESEL,
            Some(WPARAM(1)),
            Some(LPARAM(w!("").as_ptr() as isize)),
        );
    }
}

fn text_of(window: HWND) -> String {
    unsafe {
        let mut data = vec![0; GetWindowTextLengthW(window).max(0) as usize + 1];
        let length = GetWindowTextW(window, &mut data).max(0) as usize;
        String::from_utf16_lossy(&data[..length]).replace("\r\n", "\n")
    }
}

fn popup(window: HWND, menu: Menu, nonactivating: bool) -> Result<Option<usize>> {
    unsafe {
        let handle = CreatePopupMenu()?;
        let show = || {
            for (index, item) in menu.items.iter().enumerate() {
                if menu.lines.contains(&index) {
                    AppendMenuW(handle, MF_SEPARATOR, 0, PCWSTR::null())?;
                }
                let flag = if menu.checked.contains(&index) {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
                AppendMenuW(
                    handle,
                    MF_STRING | flag,
                    index + 1,
                    &HSTRING::from(item.replace('&', "&&")),
                )?;
            }
            let mut p = POINT {
                x: menu.at.x.round() as i32,
                y: menu.at.y.round() as i32,
            };
            if !ClientToScreen(window, &mut p).as_bool() {
                return Err(Error::from_thread());
            }
            let previous = GetForegroundWindow();
            if nonactivating {
                let _ = SetForegroundWindow(window);
            }
            let command = track_popup(window, handle, p);
            if nonactivating {
                if GetForegroundWindow() == window && previous != window && !previous.is_invalid() {
                    let _ = SetForegroundWindow(previous);
                }
                let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
            }
            Ok(command.checked_sub(1))
        };
        let result = show();
        let destroyed = DestroyMenu(handle);
        result.and_then(|selected| destroyed.map(|()| selected))
    }
}

pub(crate) fn track_popup(window: HWND, menu: HMENU, at: POINT) -> usize {
    unsafe {
        TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            window,
            None,
        )
        .0 as usize
    }
}

pub(crate) fn apply_native_theme() {
    type ProcAddress = unsafe extern "system" fn() -> isize;
    type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemes = unsafe extern "system" fn();
    static EXPORTS: OnceLock<Option<(SetPreferredAppMode, FlushMenuThemes)>> = OnceLock::new();
    const DEFAULT: i32 = 0;
    const FORCE_DARK: i32 = 2;
    unsafe {
        let exports = EXPORTS.get_or_init(|| {
            let theme = GetModuleHandleW(w!("uxtheme.dll")).ok()?;
            let mode = GetProcAddress(theme, PCSTR(135 as *const u8))?;
            let flush = GetProcAddress(theme, PCSTR(136 as *const u8))?;
            Some((
                transmute::<ProcAddress, SetPreferredAppMode>(mode),
                transmute::<ProcAddress, FlushMenuThemes>(flush),
            ))
        });
        if let Some((set_mode, flush)) = exports {
            set_mode(if dark_mode() { FORCE_DARK } else { DEFAULT });
            flush();
        }
    }
}

pub(crate) fn scale_of(monitor: HMONITOR) -> Result<f64> {
    let (mut dpi, mut dpi_y) = (0, 0);
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y)? };
    Ok(f64::from(dpi) / 96.0)
}

/// Without the taskbar.
pub(crate) fn work_area(monitor: HMONITOR) -> Result<PixelRect> {
    Ok(rectangle(monitor_info(monitor)?.rcWork))
}

pub(crate) fn bounds(monitor: HMONITOR) -> Result<PixelRect> {
    Ok(rectangle(monitor_info(monitor)?.rcMonitor))
}

fn monitor_info(monitor: HMONITOR) -> Result<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info).ok()? };
    Ok(info)
}

fn rectangle(area: RECT) -> PixelRect {
    PixelRect {
        x: area.left,
        y: area.top,
        width: (area.right - area.left) as u32,
        height: (area.bottom - area.top) as u32,
    }
}

/// Of a window with `content`, in pixels.
fn outer_size(content: Size, style: WINDOW_STYLE, scale: f64) -> Result<(i32, i32)> {
    let mut frame = RECT {
        right: (content.width * scale).round() as i32,
        bottom: (content.height * scale).round() as i32,
        ..Default::default()
    };
    unsafe {
        AdjustWindowRectExForDpi(
            &mut frame,
            style,
            false,
            WINDOW_EX_STYLE::default(),
            (scale * 96.0).round() as u32,
        )?;
    }
    Ok((frame.right - frame.left, frame.bottom - frame.top))
}

pub(crate) fn centred(monitor: HMONITOR, content: Size, style: WINDOW_STYLE) -> Result<PixelRect> {
    let room = work_area(monitor)?;
    let (width, height) = outer_size(content, style, scale_of(monitor)?)?;
    Ok(PixelRect {
        x: room.x + (room.width as i32 - width).max(0) / 2,
        y: room.y + (room.height as i32 - height).max(0) / 2,
        width: width as u32,
        height: height as u32,
    })
}

/// The switch of the system.
fn animations() -> bool {
    let mut on = BOOL(1);
    let to = (&raw mut on).cast();
    let _ = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(to), Default::default())
    };
    on.as_bool()
}

fn dark_mode() -> bool {
    let mut light = 1u32;
    let mut size = size_of::<u32>() as u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut light).cast()),
            Some(&mut size),
        );
    }
    light == 0
}

fn pixel_bounds(rect: Rect) -> RECT {
    RECT {
        left: rect.x.floor() as i32,
        top: rect.y.floor() as i32,
        right: rect.right().ceil() as i32,
        bottom: rect.bottom().ceil() as i32,
    }
}

fn signed_point(bits: LPARAM) -> POINT {
    POINT {
        x: i32::from(bits.0 as i16),
        y: i32::from((bits.0 >> 16) as i16),
    }
}

fn pixel_point(point: POINT) -> Point {
    Point::new(f64::from(point.x), f64::from(point.y))
}

fn mouse_button(message: u32) -> (Button, u8) {
    if matches!(message, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK) {
        (Button::Primary, 1)
    } else {
        (Button::Secondary, 2)
    }
}

fn report(error: Error) {
    eprintln!("{error}");
}
