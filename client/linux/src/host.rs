//! Windows, their input and painting. On the main thread, inside the main loop of GLib.

mod buffer;
mod desk;
mod field;
mod keys;
mod menu;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use glib::{Priority, SourceId};
use papershot_core::brand::{EDITION, NAME};
use papershot_core::canvas::Color;
use papershot_core::event::{Button, DRAG_THRESHOLD, Event, Key, Modifiers, View};
use papershot_core::geometry::{PixelRect, PixelSize, Point, Rect, Size};
use papershot_core::surface::{Clip, Cursor, Effect, Menu, Surface, TextField, Window};
use papershot_core::widgets::Theme;
use x11rb::connection::Connection as _;
use x11rb::properties::{WmHints, WmSizeHints, WmSizeHintsSpecification};
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xinput::{
    self, ConnectionExt as _, Device, GrabOwner, PointerEventFlags, XIEventMask,
};
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

use crate::canvas::Drawing;
use crate::exchange;
use buffer::Buffer;
use desk::{Client, Desk, desk, other};
use field::{Answer, Field};
use menu::{List, Picked};

/// An X11 window; 0 is none.
pub type WindowId = u32;
/// The RandR output of a monitor. A stale one is of no monitor.
pub type Display = u32;

/// In pixels of the X11 desktop. Under Wayland these are not the pixels of the monitor: the desktop
/// has the largest scale of all monitors, rounded up, and the compositor scales the rest down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub display: Display,
    pub bounds: PixelRect,
    /// Without panels and docks.
    pub room: PixelRect,
    /// Pixels per point.
    pub scale: f64,
}

impl Monitor {
    /// `area` of a picture of this monitor, `size` large, on the desktop. Neighbours stay
    /// neighbours.
    pub fn place(&self, size: PixelSize, area: PixelRect) -> PixelRect {
        let along = |at: i64, all: u32, from: u32| {
            (at as f64 * f64::from(all) / f64::from(from.max(1))).round() as i32
        };
        let across = |at| along(at, self.bounds.width, size.width);
        let down = |at| along(at, self.bounds.height, size.height);
        let (left, top) = (i64::from(area.x), i64::from(area.y));
        let (x, y) = (across(left), down(top));
        PixelRect {
            x: self.bounds.x + x,
            y: self.bounds.y + y,
            width: (across(left + i64::from(area.width)) - x) as u32,
            height: (down(top + i64::from(area.height)) - y) as u32,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Kind<'a> {
    /// Over a whole monitor, its panels too, with the keyboard. The surface has the size and scale
    /// of the picture it shows; the host stretches it, and the pointer with it.
    Overlay {
        size: PixelSize,
        scale: f64,
    },
    /// Above the others, transparent where nothing is painted. Never takes the keyboard.
    Panel,
    /// As `Panel`, with the keyboard.
    Controls,
    /// As `Panel`, and the pointer goes through it.
    Outline,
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
    /// Beside this window and with it; transparent, never takes the keyboard.
    Tab(WindowId),
}

struct Style {
    title: String,
    smallest: Size,
    /// By the window manager; the others lie above all windows of others and are never moved.
    managed: bool,
    decorated: bool,
    fixed: bool,
    clear: bool,
    above: bool,
    whole: bool,
    keyboard: bool,
    deaf: bool,
    quiet: bool,
    owner: Option<WindowId>,
    stretched: Option<(PixelSize, f64)>,
}

impl Style {
    fn of(kind: Kind<'_>) -> Self {
        let panel = Self {
            title: NAME.to_owned(),
            smallest: Size::default(),
            managed: false,
            decorated: false,
            fixed: false,
            clear: true,
            above: true,
            whole: false,
            keyboard: false,
            deaf: false,
            quiet: false,
            owner: None,
            stretched: None,
        };
        let window = |title: &str, smallest| Self {
            title: title.to_owned(),
            smallest,
            managed: true,
            decorated: true,
            clear: false,
            above: false,
            keyboard: true,
            ..Self::of(Kind::Panel)
        };
        match kind {
            Kind::Overlay { size, scale } => Self {
                managed: true,
                clear: false,
                whole: true,
                keyboard: true,
                stretched: Some((size, scale)),
                ..panel
            },
            Kind::Panel => panel,
            Kind::Controls => Self {
                managed: true,
                keyboard: true,
                ..panel
            },
            Kind::Outline => Self {
                deaf: true,
                ..panel
            },
            Kind::Window { title, smallest } => window(title, smallest),
            Kind::FixedWindow { title } => Self {
                fixed: true,
                ..window(title, Size::default())
            },
            Kind::Capture {
                title,
                smallest,
                quiet,
            } => Self {
                quiet,
                ..window(title, smallest)
            },
            Kind::Tab(owner) => Self {
                managed: true,
                above: false,
                owner: Some(owner),
                ..panel
            },
        }
    }
}

/// Runs `Effect::Copy` and `Effect::StartDrag` through `exchange`; lets the pointer go before a
/// drag, which grabs it.
pub struct Host<S: Surface> {
    window: WindowId,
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
    /// `bounds`: of the desktop, without the frame. Not shown quietly: `Window::show` follows for
    /// a window with a title. `closed`: once, however it closes.
    pub fn open(
        kind: Kind<'_>,
        bounds: PixelRect,
        surface: S,
        command: impl Fn(&Self, S::Command) + 'static,
        closed: impl Fn() + 'static,
    ) -> io::Result<Self> {
        let desk = desk()?;
        let style = Style::of(kind);
        // `keep_beside` shows a tab, with its window.
        let at_once = style.owner.is_none() && (!style.decorated || style.quiet);
        let drawing = shared_drawing()?;
        let (window, context, depth) = create(&desk, &style, bounds)?;
        let open = Rc::new(Open {
            surface: RefCell::new(surface),
            command: Box::new(command),
            closed: RefCell::new(Some(Box::new(closed))),
            drawing,
            window,
            context,
            depth,
            bounds: Cell::new(bounds),
            buffer: RefCell::default(),
            damage: Cell::default(),
            painting: Cell::default(),
            unpainted: Cell::default(),
            view: Cell::default(),
            focus: Cell::default(),
            blocked: Cell::default(),
            shown: Cell::default(),
            concealed: Cell::default(),
            rises: Cell::new(style.quiet),
            dragging: Cell::default(),
            maximized: Cell::default(),
            cursor: Cell::new(Cursor::Arrow),
            inside: Cell::default(),
            buttons: Cell::default(),
            pointer: Cell::default(),
            press: Cell::default(),
            fingers: Cell::default(),
            pinched: Cell::new(1.0),
            pressed: RefCell::default(),
            stale: RefCell::default(),
            focused: Cell::default(),
            field: RefCell::default(),
            blinks: Cell::default(),
            menu: RefCell::default(),
            tab: Cell::default(),
            moved: RefCell::default(),
            timer: RefCell::default(),
            animates: Cell::default(),
            work: RefCell::default(),
            working: Cell::default(),
            closing: Cell::default(),
            alive: Cell::new(true),
            style,
            desk: desk.clone(),
        });
        desk.add(window, open.clone());
        let host = open.host();
        open.update_view();
        if at_once && open.alive.get() {
            open.map(open.style.quiet);
            if open.style.keyboard && !open.style.quiet {
                open.activate();
            }
        }
        Ok(host)
    }

    fn alive(&self) -> Option<Rc<Open<S>>> {
        self.open.upgrade().filter(|open| open.alive.get())
    }

    /// `None`: closed.
    pub fn window(&self) -> Option<WindowId> {
        self.alive().map(|_| self.window)
    }

    /// Of the desktop, without the frame.
    pub fn bounds(&self) -> Option<PixelRect> {
        self.alive().map(|open| open.bounds.get())
    }

    pub fn place(&self, bounds: PixelRect) {
        if let Some(open) = self.alive() {
            open.hint(bounds);
            let place = ConfigureWindowAux::new()
                .x(bounds.x)
                .y(bounds.y)
                .width(bounds.width.max(1))
                .height(bounds.height.max(1));
            let _ = open.desk.conn.configure_window(self.window, &place);
            open.settle(bounds);
        }
    }

    /// `tab` moves, hides and closes with this window; `moved` says that its place is another.
    pub fn keep_beside(&self, tab: WindowId, moved: impl Fn() + 'static) {
        if let Some(open) = self.alive() {
            open.tab.set(Some(tab));
            open.moved.replace(Some(Rc::new(moved)));
            if let Some(tab) = open.desk.client(tab) {
                tab.set_shown(open.shown.get() && !open.concealed.get());
            }
        }
    }

    pub fn take_keyboard(&self) {
        if let Some(open) = self.alive() {
            open.activate();
        }
    }

    /// Above the others again, without the keyboard.
    pub fn raise(&self) {
        if let Some(open) = self.alive() {
            if open.style.managed && !open.style.above {
                open.in_front();
            } else {
                let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
                let _ = open.desk.conn.configure_window(self.window, &above);
            }
        }
    }

    pub fn is_maximized(&self) -> bool {
        self.alive().is_some_and(|open| open.maximized.get())
    }

    /// A question: `owner` stays behind it and takes no input until `release`.
    pub(crate) fn ask_over(&self, owner: Option<WindowId>) {
        let Some(open) = self.alive() else { return };
        let (desk, window) = (&open.desk, self.window);
        let kind = desk.atoms._NET_WM_WINDOW_TYPE_DIALOG;
        set(desk, window, desk.atoms._NET_WM_WINDOW_TYPE, &[kind]);
        if let Some(owner) = owner {
            let of = AtomEnum::WM_TRANSIENT_FOR;
            let kind = AtomEnum::WINDOW;
            let _ = desk
                .conn
                .change_property32(PropMode::REPLACE, window, of, kind, &[owner]);
            block(owner, true);
        }
    }
}

pub(crate) fn block(window: WindowId, blocked: bool) {
    if let Some(client) = desk().ok().and_then(|desk| desk.client(window)) {
        client.set_blocked(blocked);
    }
}

pub(crate) fn bounds_of(window: WindowId) -> Option<PixelRect> {
    Some(desk().ok()?.client(window)?.bounds())
}

fn set(desk: &Desk, window: WindowId, property: Atom, values: &[Atom]) {
    let _ =
        desk.conn
            .change_property32(PropMode::REPLACE, window, property, AtomEnum::ATOM, values);
}

fn set_title(desk: &Desk, window: WindowId, title: &str) -> io::Result<()> {
    let atoms = &desk.atoms;
    for (property, kind) in [
        (AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()),
        (atoms._NET_WM_NAME, atoms.UTF8_STRING),
    ] {
        let set = (desk.conn).change_property8(
            PropMode::REPLACE,
            window,
            property,
            kind,
            title.as_bytes(),
        );
        set.map_err(other)?;
    }
    Ok(())
}

fn create(desk: &Desk, style: &Style, bounds: PixelRect) -> io::Result<(WindowId, Gcontext, u8)> {
    let (conn, atoms) = (&desk.conn, &desk.atoms);
    let window = conn.generate_id().map_err(other)?;
    let context = conn.generate_id().map_err(other)?;
    let theme = Theme::new(View {
        dark: desk.dark.get(),
        ..View::default()
    });
    let Color { r, g, b, .. } = theme.panel;
    let screen = &conn.setup().roots[0];
    let mut depth = screen.root_depth;
    let mut visual = screen.root_visual;
    let mut look = CreateWindowAux::new()
        .bit_gravity(Gravity::NORTH_WEST)
        .override_redirect(u32::from(!style.managed))
        .background_pixel(u32::from_be_bytes([0, r, g, b]))
        .event_mask(
            EventMask::KEY_PRESS
                | EventMask::KEY_RELEASE
                | EventMask::FOCUS_CHANGE
                | EventMask::EXPOSURE
                | EventMask::STRUCTURE_NOTIFY
                | EventMask::PROPERTY_CHANGE,
        );
    if let Some((deep, colours)) = desk.clear.filter(|_| style.clear) {
        (depth, visual) = (32, deep);
        look = look.background_pixel(0).border_pixel(0).colormap(colours);
    }
    conn.create_window(
        depth,
        window,
        desk.root,
        bounds.x as i16,
        bounds.y as i16,
        bounds.width.max(1) as u16,
        bounds.height.max(1) as u16,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &look,
    )
    .map_err(other)?
    .check()
    .map_err(other)?;
    conn.create_gc(context, window, &CreateGCAux::new())
        .map_err(other)?;

    let mut events = XIEventMask::BUTTON_PRESS
        | XIEventMask::BUTTON_RELEASE
        | XIEventMask::MOTION
        | XIEventMask::ENTER
        | XIEventMask::LEAVE
        | XIEventMask::DEVICE_CHANGED;
    if desk.gestures {
        // GESTURE_PINCH_BEGIN, _UPDATE, _END.
        events |= XIEventMask::from(1_u32 << 27 | 1 << 28 | 1 << 29);
    }
    let events = xinput::EventMask {
        deviceid: Device::ALL_MASTER.into(),
        mask: vec![events],
    };
    conn.xinput_xi_select_events(window, &[events])
        .map_err(other)?;
    if style.deaf {
        let (input, all) = (SK::INPUT, SO::SET);
        conn.shape_rectangles(all, input, ClipOrdering::UNSORTED, window, 0, 0, &[])
            .map_err(other)?;
    }

    let text = |property: Atom, kind: Atom, value: &[u8]| {
        conn.change_property8(PropMode::REPLACE, window, property, kind, value)
            .map_err(other)
    };
    set_title(desk, window, &style.title)?;
    // The desktop finds the name and the icon by the file named so.
    let class = format!("{EDITION}\0{EDITION}\0");
    text(
        AtomEnum::WM_CLASS.into(),
        AtomEnum::STRING.into(),
        class.as_bytes(),
    )?;
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms._NET_WM_PID,
        AtomEnum::CARDINAL,
        &[std::process::id()],
    )
    .map_err(other)?;
    let protocols = [atoms.WM_DELETE_WINDOW, atoms._NET_WM_PING];
    set(desk, window, atoms.WM_PROTOCOLS, &protocols);
    let kind = if style.owner.is_some() {
        atoms._NET_WM_WINDOW_TYPE_UTILITY
    } else {
        atoms._NET_WM_WINDOW_TYPE_NORMAL
    };
    set(desk, window, atoms._NET_WM_WINDOW_TYPE, &[kind]);
    let mut hints = WmHints::new();
    hints.input = Some(style.keyboard);
    hints.set(conn, window).map_err(other)?;
    if !style.decorated {
        let bare = [2_u32, 0, 0, 0, 0];
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms._MOTIF_WM_HINTS,
            atoms._MOTIF_WM_HINTS,
            &bare,
        )
        .map_err(other)?;
    }
    if let Some(owner) = style.owner {
        conn.change_property32(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            &[owner],
        )
        .map_err(other)?;
    }
    Ok((window, context, depth))
}

impl<S: Surface + 'static> Window<S> for Host<S> {
    fn update(&self, change: impl FnOnce(&mut S) -> Vec<Effect<S::Command>>) {
        if let Some(open) = self.alive() {
            let effects = change(&mut open.surface.borrow_mut());
            open.dispatch(Work::Effects(effects));
        }
    }

    fn show(&self) {
        if let Some(open) = self.alive() {
            open.reveal(false);
            open.activate();
        }
    }

    fn bring_back(&self) {
        if let Some(open) = self.alive() {
            open.reveal(true);
        }
    }

    fn hide(&self) {
        if let Some(open) = self.alive() {
            open.hide();
        }
    }

    fn leave(&self) {
        // The window manager gives the keyboard to the window that had it before.
        self.hide();
    }

    fn close(&self) {
        if let Some(open) = self.alive() {
            open.finish();
        }
    }

    fn is_open(&self) -> bool {
        self.alive().is_some()
    }
}

type OnCommand<S> = Box<dyn Fn(&Host<S>, <S as Surface>::Command)>;

enum Work<S: Surface> {
    Event(Event),
    Effects(Vec<Effect<S::Command>>),
    Close,
}

#[derive(Clone, Copy)]
struct Press {
    time: u32,
    at: Point,
    button: u32,
    clicks: u32,
}

struct Open<S: Surface> {
    surface: RefCell<S>,
    command: OnCommand<S>,
    closed: RefCell<Option<Box<dyn Fn()>>>,
    drawing: Rc<Drawing>,
    desk: Rc<Desk>,
    style: Style,
    window: WindowId,
    context: Gcontext,
    depth: u8,
    bounds: Cell<PixelRect>,
    buffer: RefCell<Option<Buffer>>,
    /// In pixels of the window.
    damage: Cell<Option<PixelRect>>,
    /// A paint is due.
    painting: Cell<bool>,
    unpainted: Cell<bool>,
    view: Cell<Option<View>>,
    focus: Cell<bool>,
    blocked: Cell<bool>,
    shown: Cell<bool>,
    /// Hidden for a drag out of it: without its window the drag would end.
    concealed: Cell<bool>,
    /// Comes to the front once it is there.
    rises: Cell<bool>,
    dragging: Cell<bool>,
    maximized: Cell<bool>,
    cursor: Cell<Cursor>,
    inside: Cell<bool>,
    buttons: Cell<u8>,
    pointer: Cell<Point>,
    press: Cell<Option<Press>>,
    /// When two fingers moved last, as the time of an event.
    fingers: Cell<Option<u32>>,
    pinched: Cell<f64>,
    /// Keys pressed in this window, and those held since before it had the keyboard.
    pressed: RefCell<Vec<Keycode>>,
    stale: RefCell<Vec<Keycode>>,
    focused: Cell<Option<Instant>>,
    field: RefCell<Option<Field>>,
    blinks: Cell<bool>,
    menu: RefCell<Option<Host<List>>>,
    tab: Cell<Option<WindowId>>,
    moved: RefCell<Option<Rc<dyn Fn()>>>,
    timer: RefCell<Option<SourceId>>,
    /// The last picture of a movement.
    animates: Cell<Option<Instant>>,
    work: RefCell<VecDeque<Work<S>>>,
    working: Cell<bool>,
    closing: Cell<bool>,
    alive: Cell<bool>,
}

const FRAME: Duration = Duration::from_millis(16);
const BLINK: Duration = Duration::from_millis(600);
const HELD_KEYS: Duration = Duration::from_millis(150);
/// Milliseconds.
const DOUBLE_CLICK: u32 = 400;
/// The master pointer of every X server.
const POINTER: u16 = 2;

impl<S: Surface + 'static> Open<S> {
    fn host(self: &Rc<Self>) -> Host<S> {
        Host {
            window: self.window,
            open: Rc::downgrade(self),
        }
    }

    fn emit(self: &Rc<Self>, event: Event) {
        self.dispatch(Work::Event(event));
    }

    fn dispatch(self: &Rc<Self>, work: Work<S>) {
        if !self.alive.get() {
            return;
        }
        self.work.borrow_mut().push_back(work);
        if self.working.replace(true) {
            return;
        }
        while self.alive.get() {
            let work = self.work.borrow_mut().pop_front();
            let Some(work) = work else { break };
            let effects = match work {
                Work::Event(event) => self.surface.borrow_mut().event(&event, &*self.drawing),
                Work::Effects(effects) => effects,
                Work::Close => self.surface.borrow_mut().close(&*self.drawing),
            };
            for effect in effects {
                if !self.alive.get() {
                    break;
                }
                let copying = matches!(effect, Effect::Copy(_));
                if let Err(error) = self.effect(effect) {
                    eprintln!("{error}");
                    if copying {
                        self.emit(Event::CopyFailed);
                        break;
                    }
                }
            }
        }
        self.working.set(false);
        if self.closing.get() {
            self.finish();
        }
    }

    fn effect(self: &Rc<Self>, effect: Effect<S::Command>) -> io::Result<()> {
        match effect {
            Effect::Redraw(rect) => self.redraw(rect),
            Effect::Close => self.closing.set(true),
            Effect::Cursor(cursor) => {
                self.cursor.set(cursor);
                self.show_cursor();
            }
            Effect::EditText(field) => self.edit(field),
            Effect::Menu(menu) => {
                if let Err(error) = self.pop_up(menu) {
                    self.emit(Event::Menu(None));
                    return Err(error);
                }
            }
            Effect::WakeAfter(delay) => {
                let open = Rc::downgrade(self);
                let timer = glib::timeout_add_local_once(delay, move || {
                    if let Some(open) = open.upgrade() {
                        open.timer.take();
                        open.emit(Event::Wake);
                    }
                });
                if let Some(old) = self.timer.replace(Some(timer)) {
                    old.remove();
                }
            }
            Effect::Animate => self.animate(),
            Effect::Copy(clip) => exchange::copy(clip)?,
            Effect::StartDrag(files) => {
                self.let_pointer_go();
                self.dragging.set(true);
                let open = Rc::downgrade(self);
                let started = exchange::drag(self.window, &files, move |dropped| {
                    if let Some(open) = open.upgrade() {
                        open.drag_ended(dropped);
                    }
                });
                if started.is_err() {
                    self.drag_ended(false);
                }
                started?;
            }
            Effect::MoveWindow => self.move_window(),
            Effect::Title(title) => set_title(&self.desk, self.window, &title)?,
            Effect::Command(command) => (self.command)(&self.host(), command),
        }
        Ok(())
    }

    fn drag_ended(self: &Rc<Self>, dropped: bool) {
        self.dragging.set(false);
        self.release_buttons();
        if self.concealed.get() {
            self.unmap();
            self.set_seen(true);
        }
        self.emit(Event::DragEnd { dropped });
    }

    /// Before a grab by someone else: the press has given it to this window.
    fn let_pointer_go(&self) {
        let conn = &self.desk.conn;
        let _ = conn.xinput_xi_ungrab_device(x11rb::CURRENT_TIME, POINTER);
        let _ = conn.sync();
    }

    fn move_window(self: &Rc<Self>) {
        let atoms = &self.desk.atoms;
        if self.press.get().is_some_and(|press| press.clicks > 1) {
            let toggle = [
                2,
                atoms._NET_WM_STATE_MAXIMIZED_HORZ,
                atoms._NET_WM_STATE_MAXIMIZED_VERT,
                1,
                0,
            ];
            let (window, state) = (self.window, atoms._NET_WM_STATE);
            return self.desk.tell_manager(window, state, toggle);
        }
        self.let_pointer_go();
        self.release_buttons();
        let (bounds, at) = (self.bounds.get(), self.pointer.get());
        let root = |start: i32, at: f64| (start + at.round() as i32) as u32;
        // 8: by the pointer; the first button; from an application.
        let data = [root(bounds.x, at.x), root(bounds.y, at.y), 8, 1, 1];
        self.desk
            .tell_manager(self.window, atoms._NET_WM_MOVERESIZE, data);
    }

    // Showing.

    fn hint(&self, bounds: PixelRect) {
        let points = |length: f64| (length * self.desk.scale.get()).round() as i32;
        let Size { width, height } = self.style.smallest;
        let given = WmSizeHintsSpecification::UserSpecified;
        let size = (bounds.width.max(1) as i32, bounds.height.max(1) as i32);
        let smallest = if self.style.fixed {
            size
        } else {
            (points(width).max(1), points(height).max(1))
        };
        let hints = WmSizeHints {
            position: Some((given, bounds.x, bounds.y)),
            size: Some((given, size.0, size.1)),
            min_size: Some(smallest),
            max_size: self.style.fixed.then_some(size),
            // The place is that of the content, not of the frame around it.
            win_gravity: Some(Gravity::STATIC),
            ..WmSizeHints::default()
        };
        let _ = hints.set_normal_hints(&self.desk.conn, self.window);
    }

    /// `quietly`: the keyboard stays where it is.
    fn map(self: &Rc<Self>, quietly: bool) {
        if self.shown.replace(true) {
            return;
        }
        let (conn, atoms) = (&self.desk.conn, &self.desk.atoms);
        let bounds = self.bounds.get();
        self.hint(bounds);
        // It lay without its frame meanwhile, and that elsewhere.
        let place = ConfigureWindowAux::new().x(bounds.x).y(bounds.y);
        let _ = conn.configure_window(self.window, &place);
        // The window manager empties it when a window goes.
        let mut state = Vec::new();
        if self.style.above {
            state.push(atoms._NET_WM_STATE_ABOVE);
        }
        if self.style.whole {
            state.push(atoms._NET_WM_STATE_FULLSCREEN);
        }
        if !self.style.decorated {
            state.extend([
                atoms._NET_WM_STATE_SKIP_TASKBAR,
                atoms._NET_WM_STATE_SKIP_PAGER,
            ]);
        }
        set(&self.desk, self.window, atoms._NET_WM_STATE, &state);
        if quietly && self.style.keyboard {
            let _ = conn.change_property32(
                PropMode::REPLACE,
                self.window,
                atoms._NET_WM_USER_TIME,
                AtomEnum::CARDINAL,
                &[0],
            );
        } else {
            let _ = conn.delete_property(self.window, atoms._NET_WM_USER_TIME);
            if let Some(token) = self.desk.token.take() {
                let _ = conn.change_property8(
                    PropMode::REPLACE,
                    self.window,
                    atoms._NET_STARTUP_ID,
                    atoms.UTF8_STRING,
                    token.as_bytes(),
                );
            }
        }
        // The pixels are ready when the window appears.
        self.paint();
        let _ = conn.map_window(self.window);
        let _ = conn.flush();
    }

    fn unmap(self: &Rc<Self>) {
        if self.shown.replace(false) {
            let _ = self.desk.conn.unmap_window(self.window);
            let _ = self.desk.conn.flush();
            self.inside.set(false);
            self.focus(false);
        }
    }

    fn set_seen(&self, seen: bool) {
        let (conn, atoms) = (&self.desk.conn, &self.desk.atoms);
        self.concealed.set(!seen);
        if seen {
            let _ = conn.delete_property(self.window, atoms._NET_WM_WINDOW_OPACITY);
            let whole = x11rb::NONE;
            let _ = conn.shape_mask(SO::SET, SK::INPUT, self.window, 0, 0, whole);
        } else {
            let _ = conn.change_property32(
                PropMode::REPLACE,
                self.window,
                atoms._NET_WM_WINDOW_OPACITY,
                AtomEnum::CARDINAL,
                &[0],
            );
            let (input, all) = (SK::INPUT, SO::SET);
            let order = ClipOrdering::UNSORTED;
            let _ = conn.shape_rectangles(all, input, order, self.window, 0, 0, &[]);
        }
        let _ = conn.flush();
    }

    fn conceal(self: &Rc<Self>) {
        // A pulled tab hides with its window before its drag begins, which needs the button held.
        let pulled = self.style.owner.is_some() && self.buttons.get() != 0;
        if self.dragging.get() || pulled {
            self.set_seen(false);
        } else {
            self.unmap();
        }
        // Nobody sees the rest of a movement.
        if self.animates.take().is_some() {
            self.emit(Event::Frame(Duration::MAX));
        }
    }

    fn hide(self: &Rc<Self>) {
        self.show_tab(false);
        self.conceal();
    }

    fn reveal(self: &Rc<Self>, quietly: bool) {
        if self.concealed.get() {
            self.set_seen(true);
        }
        self.map(quietly);
        self.show_tab(true);
    }

    fn show_tab(&self, shown: bool) {
        let tab = self.tab.get().and_then(|tab| self.desk.client(tab));
        if let Some(tab) = tab {
            tab.set_shown(shown);
        }
    }

    fn activate(&self) {
        // As a pager asks: the window manager does not ask whether the user is busy elsewhere.
        let data = [2, x11rb::CURRENT_TIME, 0, 0, 0];
        let active = self.desk.atoms._NET_ACTIVE_WINDOW;
        self.desk.tell_manager(self.window, active, data);
        let _ = self.desk.conn.flush();
    }

    /// Without the keyboard. KWin raises an inactive window only by the first way, mutter by the
    /// second.
    fn in_front(&self) {
        let atoms = &self.desk.atoms;
        let (state, above) = (atoms._NET_WM_STATE, atoms._NET_WM_STATE_ABOVE);
        for on in [1, 0] {
            self.desk
                .tell_manager(self.window, state, [on, above, 0, 1, 0]);
        }
        // Milliseconds of the clock the X server has too. mutter raises no window that was used
        // before the active one.
        let now = (glib::monotonic_time() / 1000) as u32;
        let (conn, window) = (&self.desk.conn, self.window);
        let time = atoms._NET_WM_USER_TIME;
        let kind = AtomEnum::CARDINAL;
        let _ = conn.change_property32(PropMode::REPLACE, window, time, kind, &[now]);
        let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        let _ = conn.configure_window(window, &above);
        let _ = self.desk.conn.flush();
    }

    /// Asks no one.
    fn finish(self: &Rc<Self>) {
        if self.working.get() {
            // After the effects that are left.
            return self.closing.set(true);
        }
        self.focus(false);
        if !self.alive.replace(false) {
            return;
        }
        if let Some(menu) = self.menu.take() {
            self.desk.menu.set(None);
            menu.close();
        }
        if let Some(tab) = self.tab.take().and_then(|tab| self.desk.client(tab)) {
            tab.end();
        }
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        self.desk.forget(self.window);
        let conn = &self.desk.conn;
        if let Some(buffer) = self.buffer.take() {
            buffer.free(conn);
        }
        let _ = conn.free_gc(self.context);
        let _ = conn.destroy_window(self.window);
        let _ = conn.flush();
        let closed = self.closed.take();
        if let Some(closed) = closed {
            closed();
        }
    }

    // Painting.

    /// Pixels of the window for one of the surface.
    fn stretch(&self) -> Point {
        let Some((size, _)) = self.style.stretched else {
            return Point::new(1.0, 1.0);
        };
        let bounds = self.bounds.get();
        let part = |all: u32, own: u32| f64::from(all.max(1)) / f64::from(own.max(1));
        Point::new(
            part(bounds.width, size.width),
            part(bounds.height, size.height),
        )
    }

    fn on_surface(&self, at: Point) -> Point {
        let stretch = self.stretch();
        Point::new(at.x / stretch.x, at.y / stretch.y)
    }

    fn update_view(self: &Rc<Self>) {
        let bounds = self.bounds.get();
        let (size, scale) = match self.style.stretched {
            Some(own) => own,
            None => (bounds.size(), self.desk.scale.get()),
        };
        let view = View {
            size: Size {
                width: size.width.into(),
                height: size.height.into(),
            },
            scale,
            dark: self.desk.dark.get(),
        };
        if self.view.replace(Some(view)) != Some(view) {
            self.emit(Event::View(view));
            self.damage(PixelRect {
                x: 0,
                y: 0,
                ..bounds
            });
        }
    }

    fn redraw(self: &Rc<Self>, rect: Rect) {
        let stretch = self.stretch();
        let area = Rect::new(
            rect.x * stretch.x,
            rect.y * stretch.y,
            rect.width * stretch.x,
            rect.height * stretch.y,
        );
        // A stretched pixel leans on its neighbours.
        let margin = if stretch == Point::new(1.0, 1.0) {
            0.0
        } else {
            stretch.x.max(stretch.y).ceil()
        };
        self.damage(PixelRect::covering(area.inset(-margin)));
    }

    fn damage(self: &Rc<Self>, area: PixelRect) {
        let area = area.within(self.bounds.get().size());
        if area.width == 0 || area.height == 0 {
            return;
        }
        self.damage.set(Some(match self.damage.get() {
            Some(old) => {
                PixelRect::covering(papershot_core::document::union(old.into(), area.into()))
            }
            None => area,
        }));
        if self.shown.get() && !self.painting.replace(true) {
            let open = Rc::downgrade(self);
            glib::idle_add_local_full(Priority::HIGH_IDLE, move || {
                if let Some(open) = open.upgrade() {
                    open.painting.set(false);
                    open.paint();
                }
                glib::ControlFlow::Break
            });
        }
    }

    fn paint(self: &Rc<Self>) {
        if !self.alive.get() || !self.shown.get() {
            return;
        }
        let error = self.draw().err();
        let told = self.unpainted.replace(error.is_some());
        if let Some(error) = error.filter(|_| !told) {
            let what = if self.style.decorated {
                "Could not draw the window. The edits are kept."
            } else {
                // Else it would go on taking the input unseen.
                self.closing.set(true);
                self.dispatch(Work::Effects(Vec::new()));
                "Could not show the window."
            };
            crate::app::with(|app| app.tell(what, error.to_string()));
        }
    }

    fn draw(&self) -> io::Result<()> {
        let size = self.bounds.get().size();
        let Some(view) = self
            .view
            .get()
            .filter(|_| size.width > 0 && size.height > 0)
        else {
            return Ok(());
        };
        let mut slot = self.buffer.borrow_mut();
        let conn = &self.desk.conn;
        let mut damage = self.damage.take();
        if slot.as_ref().is_none_or(|buffer| buffer.size != size) {
            if let Some(old) = slot.take() {
                old.free(conn);
            }
            *slot = Some(Buffer::new(conn, size)?);
            damage = Some(PixelRect {
                x: 0,
                y: 0,
                width: size.width,
                height: size.height,
            });
        }
        let (Some(buffer), Some(damage)) = (&*slot, damage) else {
            return Ok(());
        };
        let damage = damage.within(size);
        let context = cairo::Context::new(&buffer.surface).map_err(other)?;
        let area = Rect::from(damage);
        context.rectangle(area.x, area.y, area.width, area.height);
        context.clip();
        context.set_operator(cairo::Operator::Source);
        if self.style.clear {
            context.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        } else {
            let Color { r, g, b, .. } = Theme::new(view).panel;
            let [r, g, b] = [r, g, b].map(|channel| f64::from(channel) / 255.0);
            context.set_source_rgb(r, g, b);
        }
        context.paint().map_err(other)?;
        context.set_operator(cairo::Operator::Over);
        let stretch = self.stretch();
        context.scale(stretch.x, stretch.y);
        self.drawing.paint(&context, |canvas| {
            self.surface.borrow_mut().paint(canvas);
            if let Some(field) = &mut *self.field.borrow_mut() {
                field.paint(canvas, view.scale, self.focus.get(), &self.drawing);
            }
        })?;
        drop(context);
        buffer.show(conn, self.window, self.context, self.depth, damage)
    }

    fn exposed(self: &Rc<Self>, area: PixelRect) {
        let slot = self.buffer.borrow();
        let size = self.bounds.get().size();
        match slot.as_ref().filter(|buffer| buffer.size == size) {
            Some(buffer) => {
                let (conn, area) = (&self.desk.conn, area.within(size));
                if area.width > 0 && area.height > 0 {
                    let _ = buffer.show(conn, self.window, self.context, self.depth, area);
                }
            }
            None => {
                drop(slot);
                self.damage(area);
            }
        }
    }

    fn animate(self: &Rc<Self>) {
        let seen = self.shown.get() && !self.concealed.get();
        if !self.desk.animations.get() || !seen {
            return self.emit(Event::Frame(Duration::MAX));
        }
        if self.animates.get().is_some() {
            return;
        }
        self.animates.set(Some(Instant::now()));
        let open = Rc::downgrade(self);
        glib::timeout_add_local_once(FRAME, move || {
            if let Some(open) = open.upgrade()
                && let Some(last) = open.animates.take()
            {
                // A late picture does not skip the movement.
                let passed = last.elapsed().min(Duration::from_millis(50));
                open.emit(Event::Frame(passed));
            }
        });
    }

    // The place.

    fn settle(self: &Rc<Self>, bounds: PixelRect) {
        if self.bounds.replace(bounds) == bounds {
            return;
        }
        self.update_view();
        let moved = self.moved.borrow().clone();
        if let Some(moved) = moved {
            moved();
        }
    }

    fn configured(self: &Rc<Self>, news: &ConfigureNotifyEvent) {
        let (conn, root) = (&self.desk.conn, self.desk.root);
        // One from the server counts from the frame, one that was sent from the desktop.
        let sent = news.response_type & 0x80 != 0;
        let mut at = (i32::from(news.x), i32::from(news.y));
        if self.style.managed && !sent {
            let place = conn.translate_coordinates(self.window, root, 0, 0);
            if let Some(place) = place.ok().and_then(|place| place.reply().ok()) {
                at = (place.dst_x.into(), place.dst_y.into());
            }
        }
        self.settle(PixelRect {
            x: at.0,
            y: at.1,
            width: news.width.into(),
            height: news.height.into(),
        });
    }

    // Text.

    fn edit(self: &Rc<Self>, config: Option<TextField>) {
        let mut slot = self.field.borrow_mut();
        let mut areas: Vec<Rect> = slot.iter().map(Field::area).collect();
        match (config, &mut *slot) {
            (Some(config), Some(field)) => field.restyle(config),
            (Some(config), none) => {
                self.desk.compose.borrow_mut().reset();
                *none = Some(Field::new(config));
            }
            (None, field) => *field = None,
        }
        areas.extend(slot.iter().map(Field::area));
        drop(slot);
        for area in areas {
            self.redraw(area);
        }
        self.blink();
        self.show_cursor();
    }

    fn redraw_field(self: &Rc<Self>) {
        let area = self.field.borrow().as_ref().map(Field::area);
        if let Some(area) = area {
            self.redraw(area);
        }
    }

    fn blink(self: &Rc<Self>) {
        if self.blinks.get() || !self.focus.get() || self.field.borrow().is_none() {
            return;
        }
        self.blinks.set(true);
        let open = Rc::downgrade(self);
        glib::timeout_add_local(BLINK, move || {
            let Some(open) = open.upgrade().filter(|open| open.alive.get()) else {
                return glib::ControlFlow::Break;
            };
            if let Some(field) = open
                .field
                .borrow_mut()
                .as_mut()
                .filter(|_| open.focus.get())
            {
                field.tick();
            } else {
                open.blinks.set(false);
                return glib::ControlFlow::Break;
            }
            open.redraw_field();
            glib::ControlFlow::Continue
        });
    }

    fn typed(self: &Rc<Self>, text: &str) {
        let whole = self.field.borrow_mut().as_mut().map(|field| {
            field.insert(text);
            field.text().to_owned()
        });
        if let Some(whole) = whole {
            self.redraw_field();
            self.emit(Event::Text(whole));
        }
    }

    /// `true`: the field has taken the key.
    fn key_of_field(self: &Rc<Self>, code: Keycode, state: u32) -> bool {
        let sym = self.desk.layout.borrow().keysym(code, state);
        let held = keys::modifiers(state);
        let answer = {
            let mut slot = self.field.borrow_mut();
            let Some(field) = slot.as_mut() else {
                return false;
            };
            // The keys of digits edit while Num Lock is off.
            let key = edits(sym).or(keys::key(code).filter(|key| !is_number(*key)));
            match key {
                Some(key) => field.key(key, held, &self.drawing),
                None if held.control || held.alt || held.meta => Answer::Pass,
                None => Answer::Type,
            }
        };
        match answer {
            Answer::Pass => return false,
            Answer::Moved => self.redraw_field(),
            Answer::Changed => self.typed(""),
            Answer::Copy(text) => self.copy_text(text),
            Answer::Cut(text) => {
                self.copy_text(text);
                self.typed("");
            }
            Answer::Paste => {
                let (conn, atoms) = (&self.desk.conn, &self.desk.atoms);
                let _ = conn.convert_selection(
                    self.window,
                    atoms.CLIPBOARD,
                    atoms.UTF8_STRING,
                    atoms.PASTED,
                    x11rb::CURRENT_TIME,
                );
            }
            Answer::Type => {
                let text = self.desk.compose.borrow_mut().text(sym);
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    self.typed(&text);
                }
            }
        }
        true
    }

    fn copy_text(self: &Rc<Self>, text: String) {
        if let Err(error) = exchange::copy(Clip::Text(text)) {
            eprintln!("{error}");
        }
    }

    fn pasted(self: &Rc<Self>, property: Atom) {
        if property == x11rb::NONE {
            return;
        }
        let (conn, any) = (&self.desk.conn, AtomEnum::ANY);
        let reply = conn.get_property(true, self.window, property, any, 0, 1 << 20);
        if let Some(reply) = reply.ok().and_then(|reply| reply.reply().ok())
            && reply.type_ == self.desk.atoms.UTF8_STRING
        {
            self.typed(&String::from_utf8_lossy(&reply.value));
        }
    }

    // Keys.

    fn focus(self: &Rc<Self>, focus: bool) {
        if self.focus.replace(focus) == focus {
            return;
        }
        self.pressed.take();
        self.stale.take();
        self.focused.set(focus.then(Instant::now));
        if focus {
            self.stale.replace(held_keys(&self.desk));
            // XWayland lets go of what is held while the keyboard changes hands, and presses it
            // again some time after the focus, with an event or without.
            let open = Rc::downgrade(self);
            glib::timeout_add_local_once(HELD_KEYS, move || {
                if let Some(open) = open.upgrade().filter(|open| open.focus.get()) {
                    let pressed = open.pressed.borrow();
                    let held = held_keys(&open.desk).into_iter();
                    let held = held.filter(|key| !pressed.contains(key));
                    open.stale.borrow_mut().extend(held);
                }
            });
        }
        self.desk.compose.borrow_mut().reset();
        if !focus {
            self.end_menu(None);
        }
        self.redraw_field();
        self.blink();
        self.emit(Event::Focus(focus));
    }

    fn key_down(self: &Rc<Self>, code: Keycode, state: u32) {
        let repeat = self.pressed.borrow().contains(&code);
        // `focus` explains.
        let new = self
            .focused
            .get()
            .is_some_and(|at| at.elapsed() < HELD_KEYS);
        if new && !repeat {
            self.stale.borrow_mut().push(code);
        }
        if self.stale.borrow().contains(&code) {
            return;
        }
        if !repeat {
            self.pressed.borrow_mut().push(code);
        }
        let key = keys::key(code);
        let modifiers = keys::modifiers(state);
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        if self.style.decorated && key == Some(Key::KeyW) && modifiers == control {
            // A held key would close the next window too.
            if !repeat {
                self.ask_to_close();
            }
            return;
        }
        if self.key_of_field(code, state) {
            return;
        }
        if let Some(key) = key {
            let sym = self.desk.layout.borrow().keysym(code, state);
            self.emit(Event::KeyDown {
                key,
                repeat,
                modifiers,
                sign: keys::sign(key, sym, modifiers),
            });
        }
    }

    fn key_up(self: &Rc<Self>, code: Keycode, state: u32) {
        self.stale.borrow_mut().retain(|key| *key != code);
        let mut pressed = self.pressed.borrow_mut();
        let own = pressed.contains(&code);
        pressed.retain(|key| *key != code);
        drop(pressed);
        if let Some(key) = keys::key(code).filter(|_| own) {
            self.emit(Event::KeyUp {
                key,
                modifiers: keys::modifiers(state),
            });
        }
    }

    fn ask_to_close(self: &Rc<Self>) {
        self.focus(false);
        self.dispatch(Work::Close);
    }

    // The pointer.

    fn show_cursor(&self) {
        let over = self.field.borrow().as_ref().is_some_and(|field| {
            field.pressed || field.contains(self.on_surface(self.pointer.get()))
        });
        let cursor = if over {
            self.desk.named_cursor("text")
        } else {
            self.desk.cursor(self.cursor.get())
        };
        let look = ChangeWindowAttributesAux::new().cursor(cursor);
        let _ = self.desk.conn.change_window_attributes(self.window, &look);
    }

    fn pointer_moved(self: &Rc<Self>, at: Point, state: u32) {
        let over = |open: &Self| {
            let at = open.on_surface(open.pointer.get());
            open.field.borrow().as_ref().is_some_and(|f| f.contains(at))
        };
        let before = over(self);
        self.pointer.set(at);
        if over(self) != before {
            self.show_cursor();
        }
        let at = self.on_surface(at);
        let selecting = {
            let mut slot = self.field.borrow_mut();
            let field = slot.as_mut().filter(|field| field.pressed);
            field.map(|field| field.follow(at, &self.drawing)).is_some()
        };
        if selecting {
            return self.redraw_field();
        }
        self.emit(Event::PointerMove {
            at,
            modifiers: keys::modifiers(state),
        });
    }

    fn pressed(self: &Rc<Self>, news: &xinput::ButtonPressEvent) {
        let at = place(news.event_x, news.event_y);
        let state = news.mods.effective;
        let (button, bit) = match news.detail {
            1 => (Button::Primary, 1),
            3 => (Button::Secondary, 2),
            // A wheel without axes.
            4..=7 if !self.emulated(news) => {
                let turned = match news.detail {
                    4 => Point::new(0.0, -1.0),
                    5 => Point::new(0.0, 1.0),
                    6 => Point::new(-1.0, 0.0),
                    _ => Point::new(1.0, 0.0),
                };
                return self.scrolled(at, turned, state, news.time);
            }
            _ => return,
        };
        self.pointer.set(at);
        if self.style.keyboard && !self.style.decorated && !self.focus.get() {
            self.activate();
        }
        let near = |old: Press| {
            let far = DRAG_THRESHOLD * self.desk.scale.get();
            let distance = (old.at.x - at.x).abs().max((old.at.y - at.y).abs());
            old.button == news.detail
                && news.time.wrapping_sub(old.time) < DOUBLE_CLICK
                && distance < far
        };
        let old = self.press.get().filter(|old| near(*old));
        let clicks = old.map_or(1, |old| old.clicks + 1);
        self.press.set(Some(Press {
            time: news.time,
            at,
            button: news.detail,
            clicks,
        }));
        let at = self.on_surface(at);
        let modifiers = keys::modifiers(state);
        {
            let mut slot = self.field.borrow_mut();
            if let Some(field) = slot.as_mut().filter(|field| field.contains(at)) {
                if button == Button::Primary {
                    field.press(at, clicks, modifiers.shift, &self.drawing);
                }
                drop(slot);
                return self.redraw_field();
            }
        }
        self.buttons.set(self.buttons.get() | bit);
        self.emit(Event::PointerDown {
            at,
            button,
            clicks,
            modifiers,
        });
    }

    fn emulated(&self, news: &xinput::ButtonPressEvent) -> bool {
        u32::from(news.flags) & u32::from(PointerEventFlags::POINTER_EMULATED) != 0
            && self.desk.has_axes(news.deviceid)
    }

    fn released(self: &Rc<Self>, news: &xinput::ButtonPressEvent) {
        self.pointer.set(place(news.event_x, news.event_y));
        let (button, bit) = match news.detail {
            1 => (Button::Primary, 1),
            3 => (Button::Secondary, 2),
            _ => return,
        };
        if button == Button::Primary
            && let Some(field) = self.field.borrow_mut().as_mut()
        {
            field.pressed = false;
        }
        self.release(button, bit, keys::modifiers(news.mods.effective));
        if !self.inside.get() && self.buttons.get() == 0 {
            self.emit(Event::PointerLeave);
        }
    }

    fn release(self: &Rc<Self>, button: Button, bit: u8, modifiers: Modifiers) {
        if self.buttons.get() & bit != 0 {
            self.buttons.set(self.buttons.get() & !bit);
            self.emit(Event::PointerUp {
                at: self.on_surface(self.pointer.get()),
                button,
                modifiers,
            });
        }
    }

    /// Menus, drags and moves take the release of the button that started them.
    fn release_buttons(self: &Rc<Self>) {
        for (button, bit) in [(Button::Primary, 1), (Button::Secondary, 2)] {
            self.release(button, bit, Modifiers::default());
        }
    }

    /// `turned`: notches, right and down.
    fn scrolled(self: &Rc<Self>, at: Point, turned: Point, state: u32, time: u32) {
        // Points: of a notch, and of the same from two fingers, for which Wayland counts ten.
        const WHEEL: f64 = 40.0;
        const FINGERS: f64 = 10.0;
        let whole = turned.x.fract() == 0.0 && turned.y.fract() == 0.0;
        if !whole {
            self.fingers.set(Some(time));
        }
        // Nothing tells one from the other, but fingers move by whole notches only by chance.
        let moving = |last: u32| time.wrapping_sub(last) < 500;
        let wheel = whole && !self.fingers.get().is_some_and(moving);
        let unit = if wheel { WHEEL } else { FINGERS } * self.view.get().map_or(1.0, |v| v.scale);
        self.emit(Event::Scroll {
            at: self.on_surface(at),
            delta: Point::new(-turned.x * unit, -turned.y * unit),
            modifiers: keys::modifiers(state),
            notches: (wheel && turned.y != 0.0).then_some(-turned.y),
        });
    }

    // The menu.

    fn pop_up(self: &Rc<Self>, menu: Menu) -> io::Result<()> {
        self.end_menu(None);
        let theme = Theme::new(View {
            scale: self.desk.scale.get(),
            ..View::default()
        });
        let (bounds, stretch) = (self.bounds.get(), self.stretch());
        let x = bounds.x + (menu.at.x * stretch.x).round() as i32;
        let y = bounds.y + (menu.at.y * stretch.y).round() as i32;
        let list = List::new(menu);
        let size = list.size(&theme, &*self.drawing);
        let (width, height) = (size.width as i32, size.height as i32);
        let monitors = self.desk.monitors()?;
        let on = monitors
            .iter()
            .map(|monitor| monitor.bounds)
            .find(|area| Rect::from(*area).contains(Point::new(x.into(), y.into())))
            .unwrap_or(bounds);
        let inside =
            |at: i32, own: i32, start: i32, all: u32| at.min(start + all as i32 - own).max(start);
        let place = PixelRect {
            x: inside(x, width, on.x, on.width),
            y: inside(y, height, on.y, on.height),
            width: width as u32,
            height: height as u32,
        };
        let open = Rc::downgrade(self);
        let list = Host::open(
            Kind::Panel,
            place,
            list,
            move |_, Picked(index)| {
                if let Some(open) = open.upgrade() {
                    open.end_menu(Some(index));
                }
            },
            || {},
        )?;
        let events = XIEventMask::BUTTON_PRESS | XIEventMask::BUTTON_RELEASE | XIEventMask::MOTION;
        let grab = self
            .desk
            .conn
            .xinput_xi_grab_device(
                list.window,
                x11rb::CURRENT_TIME,
                self.desk.cursor(Cursor::Arrow),
                POINTER,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                GrabOwner::NO_OWNER,
                &[events.into()],
            )
            .map_err(other)?;
        grab.reply().map_err(other)?;
        if let Some(list) = list.alive() {
            list.buttons.set(self.buttons.get());
        }
        self.desk.menu.set(Some(list.window));
        self.menu.replace(Some(list));
        Ok(())
    }

    /// `None`: it is only taken away, as if nothing was chosen.
    fn end_menu(self: &Rc<Self>, picked: Option<Option<usize>>) {
        let Some(menu) = self.menu.take() else { return };
        self.desk.menu.set(None);
        self.let_pointer_go();
        menu.close();
        // The menu has seen the release of the key that opened it.
        self.pressed.take();
        self.stale.replace(held_keys(&self.desk));
        self.release_buttons();
        self.emit(Event::Menu(picked.flatten()));
    }
}

/// What a key of the number pad does without Num Lock.
fn edits(sym: xkbcommon::xkb::Keysym) -> Option<Key> {
    use xkbcommon::xkb::Keysym;
    Some(match sym {
        Keysym::KP_Left => Key::ArrowLeft,
        Keysym::KP_Right => Key::ArrowRight,
        Keysym::KP_Up => Key::ArrowUp,
        Keysym::KP_Down => Key::ArrowDown,
        Keysym::KP_Home => Key::Home,
        Keysym::KP_End => Key::End,
        Keysym::KP_Delete => Key::Delete,
        _ => return None,
    })
}

fn is_number(key: Key) -> bool {
    use Key::*;
    matches!(
        key,
        Numpad0
            | Numpad1
            | Numpad2
            | Numpad3
            | Numpad4
            | Numpad5
            | Numpad6
            | Numpad7
            | Numpad8
            | Numpad9
            | NumpadDecimal
    )
}

fn place(x: i32, y: i32) -> Point {
    Point::new(f64::from(x) / 65536.0, f64::from(y) / 65536.0)
}

impl<S: Surface + 'static> Client for Open<S> {
    fn take(self: Rc<Self>, event: &XEvent) {
        if !self.alive.get() {
            return;
        }
        let atoms = &self.desk.atoms;
        match event {
            XEvent::Expose(news) => self.exposed(PixelRect {
                x: news.x.into(),
                y: news.y.into(),
                width: news.width.into(),
                height: news.height.into(),
            }),
            // Not before: the window manager would read the new time with the window, and give it
            // the keyboard.
            XEvent::MapNotify(_) if self.rises.take() => self.in_front(),
            XEvent::ConfigureNotify(news) if self.shown.get() => self.configured(news),
            XEvent::PropertyNotify(news) if news.atom == atoms._NET_WM_STATE => {
                let state = self.desk.numbers(self.window, news.atom);
                let maximized = state.contains(&atoms._NET_WM_STATE_MAXIMIZED_VERT);
                self.maximized.set(maximized);
            }
            XEvent::FocusIn(news) | XEvent::FocusOut(news) => {
                let passing = matches!(news.mode, NotifyMode::GRAB | NotifyMode::UNGRAB);
                if !passing && news.detail != NotifyDetail::POINTER {
                    self.focus(matches!(event, XEvent::FocusIn(_)));
                }
            }
            XEvent::ClientMessage(news) if news.type_ == atoms.WM_PROTOCOLS => {
                let data = news.data.as_data32();
                if data[0] == atoms._NET_WM_PING {
                    let root = self.desk.root;
                    self.desk.tell_manager(root, atoms.WM_PROTOCOLS, data);
                } else if data[0] == atoms.WM_DELETE_WINDOW && !self.blocked.get() {
                    self.ask_to_close();
                }
            }
            XEvent::SelectionNotify(news) => self.pasted(news.property),
            _ if self.blocked.get() => {}
            XEvent::KeyPress(news) => self.key_down(news.detail, u16::from(news.state).into()),
            XEvent::KeyRelease(news) => self.key_up(news.detail, u16::from(news.state).into()),
            XEvent::XkbStateNotify(news) => {
                let held = keys::modifiers(u16::from(news.mods).into());
                self.emit(Event::Modifiers(held));
            }
            XEvent::XinputMotion(news) => {
                let at = place(news.event_x, news.event_y);
                let state = news.mods.effective;
                let turned = self
                    .desk
                    .turned(news.deviceid, &news.valuator_mask, &news.axisvalues);
                if at != self.pointer.get() || turned == Point::default() {
                    self.pointer_moved(at, state);
                }
                if turned != Point::default() {
                    self.scrolled(at, turned, state, news.time);
                }
            }
            XEvent::XinputEnter(news) => {
                self.inside.set(true);
                self.desk.read_axes();
                self.pointer_moved(place(news.event_x, news.event_y), news.mods.effective);
            }
            XEvent::XinputLeave(_) => {
                self.inside.set(false);
                if self.buttons.get() == 0 {
                    self.emit(Event::PointerLeave);
                }
            }
            XEvent::XinputButtonPress(news) => self.pressed(news),
            XEvent::XinputButtonRelease(news) => self.released(news),
            XEvent::XinputGesturePinchBegin(_) => self.pinched.set(1.0),
            XEvent::XinputGesturePinchUpdate(news) => {
                let scale = f64::from(news.scale) / 65536.0;
                let factor = (scale / self.pinched.replace(scale.max(0.01))).max(0.1);
                self.emit(Event::Pinch {
                    at: self.on_surface(place(news.event_x, news.event_y)),
                    factor,
                });
            }
            _ => {}
        }
    }

    fn refresh(self: Rc<Self>) {
        self.update_view();
    }

    fn set_shown(self: Rc<Self>, shown: bool) {
        if shown {
            self.reveal(true);
        } else {
            self.hide();
        }
    }

    fn end(self: Rc<Self>) {
        self.finish();
    }

    fn set_blocked(&self, blocked: bool) {
        self.blocked.set(blocked);
    }

    fn bounds(&self) -> PixelRect {
        self.bounds.get()
    }

    fn has_pointer(&self) -> bool {
        self.inside.get()
    }

    fn has_keyboard(&self) -> bool {
        self.focus.get()
    }
}

fn held_keys(desk: &Desk) -> Vec<Keycode> {
    let reply = desk.conn.query_keymap();
    let Some(reply) = reply.ok().and_then(|reply| reply.reply().ok()) else {
        return Vec::new();
    };
    (8..=255)
        .filter(|code| reply.keys[usize::from(code / 8)] >> (code % 8) & 1 != 0)
        .collect()
}

/// Connects to the X server and joins the main loop. `changed`: the monitors are others now.
pub fn start(changed: impl Fn() + 'static) -> io::Result<()> {
    desk::start(changed)
}

thread_local! {
    static DRAWING: RefCell<Weak<Drawing>> = const { RefCell::new(Weak::new()) };
}

/// Shared by all windows, gone with the last one.
pub fn shared_drawing() -> io::Result<Rc<Drawing>> {
    DRAWING.with_borrow_mut(|shared| {
        if let Some(drawing) = shared.upgrade() {
            return Ok(drawing);
        }
        let drawing = Rc::new(Drawing::new()?);
        *shared = Rc::downgrade(&drawing);
        Ok(drawing)
    })
}

pub fn monitors() -> io::Result<Vec<Monitor>> {
    desk()?.monitors()
}

/// With the pointer when that is known, else with the active window of ours, else the first.
/// Under Wayland the pointer is known only over windows of ours.
pub fn current_monitor() -> io::Result<Monitor> {
    let desk = desk()?;
    let monitors = desk.monitors()?;
    let at = desk.pointer().or_else(|| {
        let active = Rect::from(desk.active()?);
        Some(Point::new(
            active.x + active.width / 2.0,
            active.y + active.height / 2.0,
        ))
    });
    let with = |at: Point| {
        let mut all = monitors.iter();
        all.find(|monitor| Rect::from(monitor.bounds).contains(at))
    };
    at.and_then(with)
        .or(monitors.first())
        .copied()
        .ok_or_else(|| io::Error::other("there is no monitor"))
}

/// Of the desktop. `None`: over a window of another application under Wayland.
pub fn pointer() -> Option<Point> {
    desk().ok()?.pointer()
}

/// `to`: of the desktop. Wayland lets no window do it: nothing happens there.
pub fn move_pointer(to: Point) {
    if let Ok(desk) = desk() {
        let (x, y) = (to.x.round() as i16, to.y.round() as i16);
        let _ = desk
            .conn
            .warp_pointer(x11rb::NONE, desk.root, 0, 0, 0, 0, x, y);
        let _ = desk.conn.flush();
    }
}

/// Down now, as far as the X server knows.
pub fn held() -> Modifiers {
    desk().map_or_else(|_| Modifiers::default(), |desk| desk.held())
}

/// The activation token of a shortcut or of the tray: the next window opened takes the keyboard
/// with it.
pub fn activate_with(token: String) {
    if let Ok(desk) = desk() {
        desk.token.replace(Some(token));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording of a wrong area shows what was not chosen.
    #[test]
    fn an_area_of_the_picture_lies_over_the_same_pixels_of_a_stretched_desktop() {
        let monitor = Monitor {
            display: 1,
            bounds: PixelRect {
                x: 3840,
                y: 0,
                width: 3840,
                height: 2160,
            },
            room: PixelRect::default(),
            scale: 2.0,
        };
        let size = PixelSize {
            width: 1920,
            height: 1080,
        };
        let area = |x, y, width, height| PixelRect {
            x,
            y,
            width,
            height,
        };
        let placed = monitor.place(size, area(10, 20, 101, 51));
        assert_eq!(placed, area(3860, 40, 202, 102));
        let all = monitor.place(size, area(0, 0, 1920, 1080));
        assert_eq!(all, monitor.bounds);
    }
}
