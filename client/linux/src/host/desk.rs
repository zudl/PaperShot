//! The connection to the X server, shared by all windows.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::AsRawFd as _;
use std::rc::Rc;

use gio::prelude::*;
use glib::ffi as g;
use papershot_core::event::Modifiers;
use papershot_core::geometry::{PixelRect, Point};
use papershot_core::surface::Cursor;
use x11rb::connection::Connection as _;
use x11rb::cursor::Handle as Cursors;
use x11rb::errors::ReplyOrIdError;
use x11rb::protocol::Event;
use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
use x11rb::protocol::xinput::{ConnectionExt as _, Device, DeviceClassData, Fp3232, ScrollType};
use x11rb::protocol::xkb::{
    self, ConnectionExt as _, ID, PerClientFlag, SelectEventsAux, SelectEventsAuxStateNotify,
    StatePart,
};
use x11rb::protocol::xproto::*;
use x11rb::resource_manager;
use x11rb::rust_connection::RustConnection;

use super::keys::{self, Compose, Layout};
use super::{Display, Monitor, WindowId};

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        CLIPBOARD,
        UTF8_STRING,
        WM_DELETE_WINDOW,
        WM_PROTOCOLS,
        _GTK_WORKAREAS_D0,
        _MOTIF_WM_HINTS,
        _NET_ACTIVE_WINDOW,
        _NET_STARTUP_ID,
        _NET_WM_MOVERESIZE,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_PING,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MODAL,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_USER_TIME,
        _NET_WM_WINDOW_OPACITY,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WORKAREA,
        PASTED: b"_SHOT_PASTED",
    }
}

/// An open window without the type of its surface.
pub trait Client {
    fn take(self: Rc<Self>, event: &Event);
    /// The scale or the colours of the desktop are others.
    fn refresh(self: Rc<Self>);
    /// For a tab, with its window.
    fn set_shown(self: Rc<Self>, shown: bool);
    fn end(self: Rc<Self>);
    fn set_blocked(&self, blocked: bool);
    fn bounds(&self) -> PixelRect;
    fn has_pointer(&self) -> bool;
    fn has_keyboard(&self) -> bool;
}

/// An axis of a wheel or of two fingers, which only grows or shrinks.
struct Axis {
    device: u16,
    number: u16,
    vertical: bool,
    unit: f64,
    last: f64,
}

pub struct Desk {
    pub conn: RustConnection,
    pub root: Window,
    pub atoms: Atoms,
    /// With transparency.
    pub clear: Option<(Visualid, Colormap)>,
    pub gestures: bool,
    pub scale: Cell<f64>,
    pub dark: Cell<bool>,
    pub animations: Cell<bool>,
    pub layout: RefCell<Layout>,
    pub compose: RefCell<Compose>,
    pub token: RefCell<Option<String>>,
    /// Takes the keys of all windows.
    pub menu: Cell<Option<WindowId>>,
    held: Cell<Modifiers>,
    axes: RefCell<Vec<Axis>>,
    cursors: RefCell<Option<Cursors>>,
    shapes: RefCell<HashMap<&'static str, x11rb::protocol::xproto::Cursor>>,
    queue: RefCell<VecDeque<Event>>,
    windows: RefCell<HashMap<WindowId, Rc<dyn Client>>>,
    changed: Box<dyn Fn()>,
    changing: Cell<bool>,
    lost: Cell<bool>,
    settings: RefCell<Option<gio::SignalSubscription>>,
}

thread_local! {
    static DESK: RefCell<Option<Rc<Desk>>> = const { RefCell::new(None) };
}

pub fn other(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::other(error)
}

pub fn desk() -> io::Result<Rc<Desk>> {
    let desk = DESK.with_borrow(Clone::clone);
    desk.ok_or_else(|| io::Error::other("there is no X server"))
}

pub fn start(changed: impl Fn() + 'static) -> io::Result<()> {
    let desk = Rc::new(Desk::connect(Box::new(changed)).map_err(other)?);
    let fd = desk.conn.stream().as_raw_fd();
    DESK.set(Some(desk.clone()));
    desk.read_resources();
    desk.read_axes();
    watch_settings(&desk);
    join(fd);
    Ok(())
}

impl Desk {
    fn connect(changed: Box<dyn Fn()>) -> Result<Self, ReplyOrIdError> {
        let lost = |error: x11rb::errors::ConnectError| {
            ReplyOrIdError::ConnectionError(x11rb::errors::ConnectionError::IoError(
                io::Error::other(error),
            ))
        };
        let (conn, screen) = RustConnection::connect(None).map_err(lost)?;
        let screen = &conn.setup().roots[screen];
        let root = screen.root;
        let deep = screen
            .allowed_depths
            .iter()
            .find(|depth| depth.depth == 32)
            .and_then(|depth| {
                depth
                    .visuals
                    .iter()
                    .find(|v| v.class == VisualClass::TRUE_COLOR)
            })
            .map(|visual| visual.visual_id);
        let clear = match deep {
            Some(visual) => {
                let map = conn.generate_id()?;
                conn.create_colormap(ColormapAlloc::NONE, map, root, visual)?;
                Some((visual, map))
            }
            None => None,
        };
        let atoms = Atoms::new(&conn)?.reply()?;
        let input = conn.xinput_xi_query_version(2, 4)?.reply()?;
        conn.xkb_use_extension(1, 0)?.reply()?;
        let core = ID::USE_CORE_KBD.into();
        let off = 0_u32.into();
        let repeat = PerClientFlag::DETECTABLE_AUTO_REPEAT;
        conn.xkb_per_client_flags(core, repeat, repeat, off, off, off)?;
        let state = SelectEventsAuxStateNotify {
            affect_state: StatePart::MODIFIER_STATE,
            state_details: StatePart::MODIFIER_STATE,
        };
        let maps = xkb::EventType::NEW_KEYBOARD_NOTIFY | xkb::EventType::MAP_NOTIFY;
        let parts = xkb::MapPart::KEY_TYPES | xkb::MapPart::KEY_SYMS;
        let details = SelectEventsAux::new().state_notify(state);
        conn.xkb_select_events(core, 0_u16.into(), maps, parts, parts, &details)?;
        let news = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.change_window_attributes(root, &news)?;
        conn.randr_select_input(root, NotifyMask::SCREEN_CHANGE | NotifyMask::CRTC_CHANGE)?;
        let layout = Layout::load(&conn).map_err(|error| {
            ReplyOrIdError::ConnectionError(x11rb::errors::ConnectionError::IoError(error))
        })?;
        Ok(Self {
            root,
            atoms,
            clear,
            gestures: (input.major_version, input.minor_version) >= (2, 4),
            scale: Cell::new(1.0),
            dark: Cell::new(false),
            animations: Cell::new(true),
            layout: RefCell::new(layout),
            compose: RefCell::new(Compose::new()),
            token: RefCell::default(),
            menu: Cell::default(),
            held: Cell::default(),
            axes: RefCell::default(),
            cursors: RefCell::default(),
            shapes: RefCell::default(),
            queue: RefCell::default(),
            windows: RefCell::default(),
            changed,
            changing: Cell::default(),
            lost: Cell::default(),
            settings: RefCell::default(),
            conn,
        })
    }

    pub fn add(&self, window: WindowId, client: Rc<dyn Client>) {
        self.windows.borrow_mut().insert(window, client);
    }

    pub fn forget(&self, window: WindowId) {
        self.windows.borrow_mut().remove(&window);
    }

    pub fn client(&self, window: WindowId) -> Option<Rc<dyn Client>> {
        self.windows.borrow().get(&window).cloned()
    }

    fn clients(&self) -> Vec<Rc<dyn Client>> {
        self.windows.borrow().values().cloned().collect()
    }

    /// Both are written by the desktop, under Wayland too: 192 dpi where 2 pixels are a point.
    fn read_resources(&self) {
        let Ok(resources) = resource_manager::new_from_default(&self.conn) else {
            return;
        };
        let dpi = resources.get_value::<f64>("Xft.dpi", "").ok().flatten();
        self.scale
            .set(dpi.map_or(1.0, |dpi| dpi / 96.0).clamp(1.0, 8.0));
        self.shapes.borrow_mut().clear();
        let cursors = Cursors::new(&self.conn, 0, &resources);
        self.cursors
            .replace(cursors.ok().and_then(|cursors| cursors.reply().ok()));
    }

    pub fn cursor(&self, shape: Cursor) -> x11rb::protocol::xproto::Cursor {
        self.named_cursor(match shape {
            Cursor::Arrow => "left_ptr",
            Cursor::Crosshair => "crosshair",
            Cursor::Move => "grab",
            Cursor::Moving => "grabbing",
            Cursor::Text => "text",
            Cursor::ResizeHorizontal => "ew-resize",
            Cursor::ResizeVertical => "ns-resize",
            Cursor::ResizeFalling => "nwse-resize",
            Cursor::ResizeRising => "nesw-resize",
        })
    }

    pub fn named_cursor(&self, name: &'static str) -> x11rb::protocol::xproto::Cursor {
        let mut shapes = self.shapes.borrow_mut();
        *shapes.entry(name).or_insert_with(|| {
            let cursors = self.cursors.borrow();
            let cursors = cursors.as_ref();
            cursors.map_or(x11rb::NONE, |all| {
                all.load_cursor(&self.conn, name).unwrap_or(x11rb::NONE)
            })
        })
    }

    pub fn held(&self) -> Modifiers {
        let state = self.conn.query_pointer(self.root);
        let state = state.ok().and_then(|state| state.reply().ok());
        state.map_or_else(Modifiers::default, |state| {
            keys::modifiers(u32::from(u16::from(state.mask)))
        })
    }

    pub fn pointer(&self) -> Option<Point> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        if wayland && !self.clients().iter().any(|window| window.has_pointer()) {
            return None;
        }
        let at = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some(Point::new(at.root_x.into(), at.root_y.into()))
    }

    pub fn active(&self) -> Option<PixelRect> {
        let all = self.clients();
        all.iter()
            .find(|window| window.has_keyboard())
            .map(|window| window.bounds())
    }

    pub fn numbers(&self, window: WindowId, property: Atom) -> Vec<u32> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 1024);
        let reply = reply.ok().and_then(|reply| reply.reply().ok());
        reply
            .and_then(|reply| Some(reply.value32()?.collect()))
            .unwrap_or_default()
    }

    pub fn monitors(&self) -> io::Result<Vec<Monitor>> {
        let reply = self.conn.randr_get_monitors(self.root, true);
        let monitors = reply.map_err(other)?.reply().map_err(other)?.monitors;
        // mutter names the room on every monitor, others only that of all together.
        let mut rooms = self.numbers(self.root, self.atoms._GTK_WORKAREAS_D0);
        if rooms.is_empty() {
            rooms = self.numbers(self.root, self.atoms._NET_WORKAREA);
            rooms.truncate(4);
        }
        let rooms = rooms.as_chunks::<4>().0;
        let monitor = |found: &x11rb::protocol::randr::MonitorInfo| {
            let bounds = PixelRect {
                x: found.x.into(),
                y: found.y.into(),
                width: found.width.into(),
                height: found.height.into(),
            };
            let room = rooms
                .iter()
                .map(|&[x, y, width, height]| {
                    common(
                        bounds,
                        PixelRect {
                            x: x as i32,
                            y: y as i32,
                            width,
                            height,
                        },
                    )
                })
                .find(|room| room.width > 0 && room.height > 0);
            Monitor {
                display: found.outputs.first().copied().unwrap_or_default() as Display,
                bounds,
                room: room.unwrap_or(bounds),
                scale: self.scale.get(),
            }
        };
        Ok(monitors.iter().map(monitor).collect())
    }

    pub fn tell_manager(&self, window: WindowId, kind: Atom, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, window, kind, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let _ = self.conn.send_event(false, self.root, mask, event);
    }

    /// Where the axes stand now: they move over the windows of others too.
    pub fn read_axes(&self) {
        let reply = self.conn.xinput_xi_query_device(Device::ALL_MASTER);
        let Some(reply) = reply.ok().and_then(|reply| reply.reply().ok()) else {
            return;
        };
        let mut axes = Vec::new();
        for device in reply.infos {
            for class in &device.classes {
                let DeviceClassData::Scroll(scroll) = &class.data else {
                    continue;
                };
                let last = device.classes.iter().find_map(|class| match &class.data {
                    DeviceClassData::Valuator(axis) if axis.number == scroll.number => {
                        Some(fraction(axis.value))
                    }
                    _ => None,
                });
                axes.push(Axis {
                    device: device.deviceid,
                    number: scroll.number,
                    vertical: scroll.scroll_type == ScrollType::VERTICAL,
                    unit: fraction(scroll.increment),
                    last: last.unwrap_or_default(),
                });
            }
        }
        // The answer is ahead of the events that wait: these count from the first of them.
        self.collect();
        let queue = self.queue.borrow();
        for axis in &mut axes {
            let first = queue.iter().find_map(|event| match event {
                Event::XinputMotion(e) if e.deviceid == axis.device => {
                    let mut values = values(&e.valuator_mask, &e.axisvalues);
                    values.find(|(number, _)| *number == usize::from(axis.number))
                }
                _ => None,
            });
            axis.last = first.map_or(axis.last, |(_, value)| value);
        }
        drop(queue);
        self.axes.replace(axes);
    }

    pub fn has_axes(&self, device: u16) -> bool {
        self.axes.borrow().iter().any(|axis| axis.device == device)
    }

    /// In notches of a wheel, right and down.
    pub fn turned(&self, device: u16, mask: &[u32], given: &[Fp3232]) -> Point {
        let mut turned = Point::default();
        let mut axes = self.axes.borrow_mut();
        for (number, value) in values(mask, given) {
            let mut axes = axes.iter_mut();
            let axis = axes.find(|axis| {
                axis.device == device && usize::from(axis.number) == number && axis.unit != 0.0
            });
            if let Some(axis) = axis {
                let part = (value - axis.last) / axis.unit;
                axis.last = value;
                *if axis.vertical {
                    &mut turned.y
                } else {
                    &mut turned.x
                } += part;
            }
        }
        turned
    }

    /// Whether events wait.
    fn collect(&self) -> bool {
        let mut read = self.conn.flush();
        while read.is_ok() {
            match self.conn.poll_for_event() {
                Ok(Some(event)) => self.queue.borrow_mut().push_back(event),
                Ok(None) => break,
                Err(error) => read = Err(error),
            }
        }
        if read.is_err() {
            self.lost.set(true);
        }
        self.lost.get() || !self.queue.borrow().is_empty()
    }

    fn next(&self) -> Option<Event> {
        let mut queue = self.queue.borrow_mut();
        let mut event = queue.pop_front()?;
        // Painting is slower than a mouse. The axes in an event count from their start: none is lost.
        while let (Event::XinputMotion(old), Some(Event::XinputMotion(new))) =
            (&event, queue.front())
            && old.event == new.event
            && old.deviceid == new.deviceid
        {
            event = queue.pop_front()?;
        }
        Some(event)
    }

    fn route(self: &Rc<Self>, event: &Event) {
        let window = match event {
            Event::Error(error) => return eprintln!("X11: {error:?}"),
            Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => {
                if let Ok(layout) = Layout::load(&self.conn) {
                    self.layout.replace(layout);
                }
                return;
            }
            Event::XkbStateNotify(state) => {
                let held = keys::modifiers(u16::from(state.mods).into());
                if self.held.replace(held) != held {
                    let all = self.clients();
                    let front = all.into_iter().find(|window| window.has_keyboard());
                    if let Some(front) = front {
                        front.take(event);
                    }
                }
                return;
            }
            Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => {
                return self.tell_changed();
            }
            Event::PropertyNotify(news) if news.window == self.root => {
                if news.atom == u32::from(AtomEnum::RESOURCE_MANAGER) {
                    self.read_resources();
                    self.refresh();
                    self.tell_changed();
                }
                return;
            }
            Event::XinputDeviceChanged(_) => return self.read_axes(),
            Event::KeyPress(key) | Event::KeyRelease(key) => self.menu.get().unwrap_or(key.event),
            Event::XinputMotion(e) => e.event,
            Event::XinputButtonPress(e) | Event::XinputButtonRelease(e) => e.event,
            Event::XinputEnter(e) | Event::XinputLeave(e) => e.event,
            Event::XinputGesturePinchBegin(e)
            | Event::XinputGesturePinchUpdate(e)
            | Event::XinputGesturePinchEnd(e) => e.event,
            Event::FocusIn(e) | Event::FocusOut(e) => e.event,
            Event::Expose(e) => e.window,
            Event::ConfigureNotify(e) => e.window,
            Event::MapNotify(e) => e.window,
            Event::PropertyNotify(e) => e.window,
            Event::ClientMessage(e) => e.window,
            Event::SelectionNotify(e) => e.requestor,
            _ => return,
        };
        if let Some(client) = self.client(window) {
            client.take(event);
        }
    }

    fn refresh(&self) {
        for client in self.clients() {
            client.refresh();
        }
    }

    /// Once for all that a change of the monitors brings.
    fn tell_changed(self: &Rc<Self>) {
        if !self.changing.replace(true) {
            let desk = self.clone();
            glib::idle_add_local_once(move || {
                desk.changing.set(false);
                (desk.changed)();
            });
        }
    }
}

/// The axes in an event, by their numbers.
fn values<'a>(mask: &'a [u32], given: &'a [Fp3232]) -> impl Iterator<Item = (usize, f64)> + 'a {
    let set = (0..mask.len() * 32).filter(|bit| mask[bit / 32] >> (bit % 32) & 1 != 0);
    set.zip(given.iter().map(|value| fraction(*value)))
}

fn fraction(value: Fp3232) -> f64 {
    f64::from(value.integral) + f64::from(value.frac) / 4_294_967_296.0
}

fn common(a: PixelRect, b: PixelRect) -> PixelRect {
    let end = |start: i32, length: u32| start + length as i32;
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let right = end(a.x, a.width).min(end(b.x, b.width));
    let bottom = end(a.y, a.height).min(end(b.y, b.height));
    PixelRect {
        x,
        y,
        width: (right - x).max(0) as u32,
        height: (bottom - y).max(0) as u32,
    }
}

/// Not a watch of the descriptor: replies bring events with them, which it would not see, and it
/// stands still inside the loop of a question that an event has opened.
fn join(fd: i32) {
    unsafe extern "C" fn prepare(_: *mut g::GSource, timeout: *mut i32) -> g::gboolean {
        unsafe { *timeout = -1 };
        waits()
    }
    unsafe extern "C" fn check(_: *mut g::GSource) -> g::gboolean {
        waits()
    }
    unsafe extern "C" fn dispatch(
        _: *mut g::GSource,
        _: g::GSourceFunc,
        _: g::gpointer,
    ) -> g::gboolean {
        let Ok(desk) = desk() else {
            return g::G_SOURCE_REMOVE;
        };
        if desk.lost.get() {
            // The end of the session, or of XWayland: the application ends as at a sign-out.
            unsafe { libc::raise(libc::SIGTERM) };
            return g::G_SOURCE_REMOVE;
        }
        if let Some(event) = desk.next() {
            desk.route(&event);
        }
        g::G_SOURCE_CONTINUE
    }
    fn waits() -> g::gboolean {
        desk().is_ok_and(|desk| desk.collect()).into()
    }
    static mut CALLS: g::GSourceFuncs = g::GSourceFuncs {
        prepare: Some(prepare),
        check: Some(check),
        dispatch: Some(dispatch),
        finalize: None,
        closure_callback: None,
        closure_marshal: None,
    };
    unsafe {
        let source = g::g_source_new(&raw mut CALLS, size_of::<g::GSource>() as u32);
        g::g_source_set_can_recurse(source, g::GTRUE);
        g::g_source_add_unix_fd(source, fd, g::G_IO_IN | g::G_IO_HUP | g::G_IO_ERR);
        g::g_source_attach(source, std::ptr::null_mut());
        g::g_source_unref(source);
    }
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SETTINGS: &str = "org.freedesktop.portal.Settings";

/// Colours and animations. Not waited for: the portal may only be starting.
fn watch_settings(desk: &Rc<Desk>) {
    let Ok(bus) = crate::bus::session() else {
        return;
    };
    let watch = bus.subscribe_to_signal(
        Some(PORTAL),
        Some(PORTAL_SETTINGS),
        Some("SettingChanged"),
        Some(PORTAL_PATH),
        None,
        gio::DBusSignalFlags::NONE,
        |news| {
            if let (Ok(desk), Some((space, name, value))) = (
                self::desk(),
                news.parameters.get::<(String, String, glib::Variant)>(),
            ) {
                desk.set(&space, &name, &value);
                desk.refresh();
            }
        },
    );
    desk.settings.replace(Some(watch));
    let spaces = [
        "org.freedesktop.appearance",
        "org.gnome.desktop.interface",
        "org.kde.kdeglobals.KDE",
    ];
    bus.call(
        Some(PORTAL),
        PORTAL_PATH,
        PORTAL_SETTINGS,
        "ReadAll",
        Some(&(&spaces[..],).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        |reply| {
            type All = HashMap<String, HashMap<String, glib::Variant>>;
            let all = reply.ok().and_then(|reply| reply.get::<(All,)>());
            if let (Ok(desk), Some((all,))) = (self::desk(), all) {
                for (space, values) in &all {
                    for (name, value) in values {
                        desk.set(space, name, value);
                    }
                }
                desk.refresh();
            }
        },
    );
}

impl Desk {
    fn set(&self, space: &str, name: &str, value: &glib::Variant) {
        match (space, name) {
            ("org.freedesktop.appearance", "color-scheme") => {
                self.dark.set(value.get::<u32>() == Some(1));
            }
            ("org.gnome.desktop.interface", "enable-animations") => {
                self.animations.set(value.get::<bool>() != Some(false));
            }
            ("org.kde.kdeglobals.KDE", "AnimationDurationFactor") => {
                let factor = value.get::<String>().and_then(|text| text.parse().ok());
                self.animations.set(factor != Some(0.0));
            }
            _ => {}
        }
    }
}
