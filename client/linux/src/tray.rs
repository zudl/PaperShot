//! The icon as a StatusNotifierItem with its menu, and notifications. GNOME shows such icons only
//! with the extension that Ubuntu has.

use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;

use gio::{BusNameWatcherFlags, BusType, Cancellable, DBusCallFlags, DBusConnection, DBusNodeInfo};
use glib::Variant;
use glib::VariantDict;
use glib::variant::{ObjectPath, ToVariant};
use papershot_core::brand::{EDITION, NAME};

use crate::{bus, host};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/Menu";

const INTERFACES: &str = r#"<node>
<interface name="org.kde.StatusNotifierItem">
<property name="Category" type="s" access="read"/><property name="Id" type="s" access="read"/>
<property name="Title" type="s" access="read"/><property name="Status" type="s" access="read"/>
<property name="IconName" type="s" access="read"/><property name="ItemIsMenu" type="b" access="read"/>
<property name="Menu" type="o" access="read"/><property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
<method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
<method name="ProvideXdgActivationToken"><arg type="s" direction="in"/></method>
<signal name="NewTitle"/><signal name="NewIcon"/><signal name="NewToolTip"/>
</interface>
<interface name="com.canonical.dbusmenu">
<property name="Version" type="u" access="read"/><property name="Status" type="s" access="read"/>
<property name="TextDirection" type="s" access="read"/><property name="IconThemePath" type="as" access="read"/>
<method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/>
<arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
<method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/>
<arg type="a(ia{sv})" direction="out"/></method>
<method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
<method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/>
<arg type="u" direction="in"/></method>
<method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
<method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
<method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/></method>
<signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
</interface>
</node>"#;

pub enum Line {
    Separator,
    Item {
        title: String,
        enabled: bool,
        /// As `shortcuts::menu_keys`; empty: none.
        keys: Vec<String>,
        chosen: Rc<dyn Fn()>,
    },
}

struct Shared {
    menu: Box<dyn Fn() -> Vec<Line>>,
    opened: Box<dyn Fn(bool)>,
    /// What was last given out: its places are the ids, from 1.
    lines: RefCell<Vec<Line>>,
    revision: Cell<u32>,
    note: RefCell<String>,
    update: Cell<bool>,
}

pub struct Tray {
    bus: DBusConnection,
    shared: Rc<Shared>,
}

impl Tray {
    /// `menu`: asked anew each time it opens. `opened`: it opens or closes. No tray on this desktop
    /// is no error: the icon appears when there is one.
    pub fn start(
        menu: impl Fn() -> Vec<Line> + 'static,
        opened: impl Fn(bool) + 'static,
    ) -> io::Result<Self> {
        let bus = bus::session()?;
        let shared = Rc::new(Shared {
            menu: Box::new(menu),
            opened: Box::new(opened),
            lines: RefCell::default(),
            revision: Cell::new(1),
            note: RefCell::default(),
            update: Cell::default(),
        });
        let about = DBusNodeInfo::for_xml(INTERFACES).map_err(io::Error::other)?;
        for (path, name) in [(ITEM_PATH, ITEM), (MENU_PATH, MENU)] {
            let interface = about.lookup_interface(name).expect("in the text above");
            let (called, asked) = (shared.clone(), shared.clone());
            bus.register_object(path, &interface)
                .method_call(move |_, _, _, _, method, body, answer| {
                    let given = called.call(method, &body);
                    answer.return_result(Ok(given));
                })
                .property(move |_, _, _, interface, name| asked.property(interface, name))
                .build()
                .map_err(io::Error::other)?;
        }
        // Now, and again after every restart of the panel.
        gio::bus_watch_name(
            BusType::Session,
            WATCHER,
            BusNameWatcherFlags::NONE,
            |bus, _, _| {
                let own = bus.unique_name().unwrap_or_default();
                bus.call(
                    Some(WATCHER),
                    "/StatusNotifierWatcher",
                    WATCHER,
                    "RegisterStatusNotifierItem",
                    Some(&(own.as_str(),).to_variant()),
                    None,
                    DBusCallFlags::NONE,
                    -1,
                    Cancellable::NONE,
                    |_| {},
                );
            },
            |_, _| {},
        );
        Ok(Self { bus, shared })
    }

    fn signal(&self, path: &str, interface: &str, name: &str, body: Option<&Variant>) {
        let _ = self.bus.emit_signal(None, path, interface, name, body);
    }

    /// An update is ready: the icon of rest tells it.
    pub fn update(&self) {
        self.shared.update.set(true);
        self.status(&self.shared.note.take());
    }

    /// Beside the name; empty: nothing, and the icon of rest.
    pub fn status(&self, note: &str) {
        self.shared.note.replace(note.into());
        for name in ["NewIcon", "NewTitle", "NewToolTip"] {
            self.signal(ITEM_PATH, ITEM, name, None);
        }
    }

    /// The menu is another one now.
    pub fn refresh(&self) {
        let body = (self.shared.renew(), 0i32).to_variant();
        self.signal(MENU_PATH, MENU, "LayoutUpdated", Some(&body));
    }
}

impl Shared {
    fn renew(&self) -> u32 {
        let lines = (self.menu)();
        self.lines.replace(lines);
        self.revision.set(self.revision.get() + 1);
        self.revision.get()
    }

    fn property(&self, interface: &str, name: &str) -> Variant {
        let note = self.note.borrow();
        let update = note.is_empty() && self.update.get();
        let said = if update { "(update ready)" } else { &note };
        let title = format!("{NAME} {said}").trim_end().to_owned();
        let status = if interface == MENU {
            "normal"
        } else {
            "Active"
        };
        match name {
            "Category" => "ApplicationStatus".to_variant(),
            "Id" => EDITION.to_variant(),
            "Title" => title.to_variant(),
            "Status" => status.to_variant(),
            "IconName" if update => format!("{EDITION}-update-symbolic").to_variant(),
            "IconName" if note.is_empty() => format!("{EDITION}-symbolic").to_variant(),
            "IconName" => format!("{EDITION}-recording-symbolic").to_variant(),
            // A plain click opens the menu too.
            "ItemIsMenu" => true.to_variant(),
            "Menu" => ObjectPath::try_from(MENU_PATH)
                .expect("a path")
                .to_variant(),
            "ToolTip" => ("", Vec::<(i32, i32, Vec<u8>)>::new(), title, "").to_variant(),
            "Version" => 3u32.to_variant(),
            "TextDirection" => "ltr".to_variant(),
            _ => Vec::<String>::new().to_variant(),
        }
    }

    fn call(&self, method: &str, body: &Variant) -> Option<Variant> {
        match method {
            "ProvideXdgActivationToken" => {
                if let Some((token,)) = body.get::<(String,)>() {
                    host::activate_with(token);
                }
                None
            }
            "GetLayout" => {
                let (parent, ..) = body.get::<(i32, i32, Vec<String>)>()?;
                if self.lines.borrow().is_empty() {
                    self.renew();
                }
                Some(self.layout(parent))
            }
            "GetGroupProperties" => {
                let (ids, _) = body.get::<(Vec<i32>, Vec<String>)>()?;
                let lines = self.lines.borrow();
                let count = lines.len() as i32;
                let ids = if ids.is_empty() {
                    (0..=count).collect()
                } else {
                    ids
                };
                let known = ids.into_iter().filter(|id| (0..=count).contains(id));
                let all: Vec<_> = known.map(|id| (id, about(&lines, id))).collect();
                Some((all,).to_variant())
            }
            "GetProperty" => {
                let (id, name) = body.get::<(i32, String)>()?;
                let value = about(&self.lines.borrow(), id).lookup_value(&name, None);
                let value = value.unwrap_or_else(|| "".to_variant());
                Some(Variant::tuple_from_iter([Variant::from_variant(&value)]))
            }
            "AboutToShow" => {
                self.renew();
                Some((true,).to_variant())
            }
            "AboutToShowGroup" => {
                self.renew();
                Some((vec![0i32], Vec::<i32>::new()).to_variant())
            }
            "Event" => {
                let (id, what, _, _) = body.get::<(i32, String, Variant, u32)>()?;
                self.event(id, &what);
                None
            }
            "EventGroup" => {
                let (all,) = body.get::<(Vec<(i32, String, Variant, u32)>,)>()?;
                for (id, what, _, _) in all {
                    self.event(id, &what);
                }
                Some((Vec::<i32>::new(),).to_variant())
            }
            _ => None,
        }
    }

    fn event(&self, id: i32, what: &str) {
        match what {
            "opened" if id == 0 => (self.opened)(true),
            "closed" if id == 0 => (self.opened)(false),
            "clicked" => {
                let lines = self.lines.borrow();
                let line = usize::try_from(id - 1).ok().and_then(|at| lines.get(at));
                if let Some(Line::Item { chosen, .. }) = line {
                    // After the answer: what follows can open a question and take long.
                    let chosen = chosen.clone();
                    glib::idle_add_local_once(move || chosen());
                }
            }
            _ => {}
        }
    }

    fn layout(&self, parent: i32) -> Variant {
        let lines = self.lines.borrow();
        let entry = |id: i32, children: Vec<Variant>| {
            let children = Variant::array_from_iter::<Variant>(children);
            Variant::tuple_from_iter([id.to_variant(), about(&lines, id).to_variant(), children])
        };
        let children = match parent {
            0 => (1..=lines.len() as i32)
                .map(|id| Variant::from_variant(&entry(id, Vec::new())))
                .collect(),
            _ => Vec::new(),
        };
        let tree = entry(parent, children);
        Variant::tuple_from_iter([self.revision.get().to_variant(), tree])
    }
}

fn about(lines: &[Line], id: i32) -> VariantDict {
    let about = VariantDict::new(None);
    if id == 0 {
        about.insert("children-display", "submenu");
    }
    match usize::try_from(id - 1).ok().and_then(|at| lines.get(at)) {
        Some(Line::Separator) => about.insert("type", "separator"),
        Some(Line::Item {
            title,
            enabled,
            keys,
            ..
        }) => {
            // One `_` marks a letter.
            about.insert("label", title.replace('_', "__"));
            about.insert("enabled", *enabled);
            if !keys.is_empty() {
                about.insert("shortcut", vec![keys.clone()]);
            }
        }
        None => {}
    }
    about
}

/// `unseen`: nothing here shows it.
pub fn notify(message: &str, unseen: impl FnOnce() + 'static) {
    const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
    let Ok(bus) = bus::session() else {
        return unseen();
    };
    let (title, text) = message.split_once('\n').unwrap_or((message, ""));
    let text = glib::markup_escape_text(text);
    let hints = VariantDict::new(None);
    hints.insert("desktop-entry", EDITION);
    let actions = Vec::<String>::new();
    let body = (
        NAME,
        0u32,
        EDITION,
        title,
        text.as_str(),
        actions,
        hints,
        -1i32,
    )
        .to_variant();
    bus.call(
        Some(NOTIFICATIONS),
        "/org/freedesktop/Notifications",
        NOTIFICATIONS,
        "Notify",
        Some(&body),
        None,
        DBusCallFlags::NONE,
        3000,
        Cancellable::NONE,
        move |shown| {
            if shown.is_err() {
                unseen();
            }
        },
    );
}
