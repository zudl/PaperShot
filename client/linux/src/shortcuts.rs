//! Shortcuts of the GlobalShortcuts portal, in an X11 session of the X server. The keys belong to
//! the user: the system asks once and may give others than ours.

mod grab;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gio::{DBusSignalFlags, SignalSubscription};
use glib::Variant;
use glib::VariantDict;
use glib::variant::{ObjectPath, ToVariant};
use papershot_core::event::Key;
use papershot_core::keymap::{ACTIONS, Action, Binding, Scope, key_label};

use crate::{bus, host};

const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";

const NOT_SET: &str = "Not set";

type Pressed = Rc<dyn Fn(&'static Action)>;

#[derive(Default)]
struct State {
    pressed: RefCell<Option<Pressed>>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
    /// Those of ours that wait for the portal.
    wanted: RefCell<Vec<(&'static Action, Binding)>>,
    asked: Cell<bool>,
    session: RefCell<Option<String>>,
    /// What the system says about the keys, by action; empty: it gave none.
    given: RefCell<Option<HashMap<String, String>>>,
    signals: RefCell<Vec<SignalSubscription>>,
}

thread_local! {
    static STATE: State = State::default();
}

/// Until dropped.
pub struct Hotkey {
    _grab: Option<grab::Grab>,
}

/// `pressed`: on the main thread, after `host::activate_with` had the token of the press.
/// `changed`: `given` tells something else now.
pub fn start(pressed: impl Fn(&'static Action) + 'static, changed: impl Fn() + 'static) {
    STATE.with(|state| {
        state.pressed.replace(Some(Rc::new(pressed)));
        state.changed.replace(Some(Rc::new(changed)));
    });
}

fn press(id: &str) {
    let pressed = STATE.with(|state| state.pressed.borrow().clone());
    let action = ACTIONS.iter().find(|action| action.id == id);
    if let Some((pressed, action)) = pressed.zip(action) {
        pressed(action);
    }
}

/// Under Wayland no program sees the keys of another.
fn in_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
}

/// `None`: another application has it.
pub fn register(action: &'static Action, binding: Binding) -> Option<Hotkey> {
    if !in_wayland() {
        let grab = grab::Grab::new(binding, move || press(action.id))?;
        return Some(Hotkey { _grab: Some(grab) });
    }
    STATE.with(|state| {
        state.wanted.borrow_mut().push((action, binding));
        // The others of this round come first.
        if !state.asked.replace(true) {
            glib::idle_add_local_once(ask);
        }
    });
    Some(Hotkey { _grab: None })
}

/// The portal allows it once in a session, and for all of them. A user who refused is not asked
/// again: the system remembers that.
fn ask() {
    let session = bus::token();
    let _ = bus::request(
        (SHORTCUTS, "CreateSession"),
        |token| {
            let options = VariantDict::new(None);
            options.insert("handle_token", token);
            options.insert("session_handle_token", &session);
            Variant::tuple_from_iter([options.to_variant()])
        },
        |created| match created {
            Ok(results) => {
                if let Ok(Some(session)) = results.lookup::<String>("session_handle") {
                    bind(session);
                }
            }
            Err(error) => refused(&error),
        },
    );
}

/// Ours do not work then, and nobody may be told that they do.
fn refused(error: &std::io::Error) {
    eprintln!("No global shortcuts: {error}");
    learn(Vec::new());
}

fn bind(session: String) {
    let Ok(path) = ObjectPath::try_from(session.clone()) else {
        return;
    };
    listen();
    let wanted = STATE.with(|state| {
        state.session.replace(Some(session));
        state.wanted.borrow().clone()
    });
    // Also those without keys: the user can give them some in the settings of the system.
    let all = ACTIONS
        .iter()
        .filter(|action| action.scope == Scope::Global);
    let shortcuts: Vec<_> = all
        .map(|action| {
            let about = VariantDict::new(None);
            about.insert("description", action.title);
            if let Some((_, binding)) = wanted.iter().find(|(one, _)| one.id == action.id) {
                about.insert("preferred_trigger", trigger(*binding));
            }
            (action.id, about)
        })
        .collect();
    let _ = bus::request(
        (SHORTCUTS, "BindShortcuts"),
        |token| {
            let options = VariantDict::new(None);
            options.insert("handle_token", token);
            (path, shortcuts, "", options).to_variant()
        },
        |bound| match bound {
            Ok(results) => {
                if let Ok(Some(all)) = results.lookup::<Vec<(String, VariantDict)>>("shortcuts") {
                    learn(all);
                }
            }
            Err(error) => refused(&error),
        },
    );
}

fn learn(all: Vec<(String, VariantDict)>) {
    let given = all.into_iter().map(|(id, about)| {
        let keys = about.lookup::<String>("trigger_description");
        (id, plain(&keys.ok().flatten().unwrap_or_default()))
    });
    let given = given.collect();
    let changed = STATE.with(|state| {
        state.given.replace(Some(given));
        state.changed.borrow().clone()
    });
    if let Some(changed) = changed {
        changed();
    }
}

/// GNOME writes `Press <Control><Alt>5`, KDE `Ctrl+Alt+5`.
fn plain(keys: &str) -> String {
    let keys = keys.strip_prefix("Press ").unwrap_or(keys);
    let keys = keys.replace("<Control>", "Ctrl+").replace('<', "");
    keys.replace('>', "+")
}

fn listen() {
    let Ok(bus) = bus::session() else {
        return;
    };
    let on = |signal: &str, heard: fn(&Variant)| {
        bus.subscribe_to_signal(
            None,
            Some(SHORTCUTS),
            Some(signal),
            Some(bus::PORTAL_PATH),
            None,
            DBusSignalFlags::NONE,
            move |signal| heard(signal.parameters),
        )
    };
    let signals = vec![
        on("Activated", |body| {
            let Some((session, id, _, options)) =
                body.get::<(ObjectPath, String, u64, VariantDict)>()
            else {
                return;
            };
            if !is_ours(&session) {
                return;
            }
            if let Ok(Some(token)) = options.lookup::<String>("activation_token") {
                host::activate_with(token);
            }
            press(&id);
        }),
        on("ShortcutsChanged", |body| {
            if let Some((session, all)) = body.get::<(ObjectPath, Vec<(String, VariantDict)>)>()
                && is_ours(&session)
            {
                learn(all);
            }
        }),
    ];
    STATE.with(|state| state.signals.replace(signals));
}

fn is_ours(session: &ObjectPath) -> bool {
    STATE.with(|state| state.session.borrow().as_deref() == Some(session.as_str()))
}

/// The keys the system has for `action`. `None`: ours count, or it has not answered yet.
pub fn given(action: &Action) -> Option<String> {
    if !in_wayland() || action.scope != Scope::Global {
        return None;
    }
    STATE.with(|state| {
        let given = state.given.borrow();
        given.as_ref().map(|given| match given.get(action.id) {
            Some(keys) if !keys.is_empty() => keys.clone(),
            _ => NOT_SET.into(),
        })
    })
}

/// Where the user changes them: the portal opens it from its version 2 on, else the settings.
pub fn configure() {
    let session = STATE.with(|state| state.session.borrow().clone());
    let asked = session.and_then(|session| {
        let path = ObjectPath::try_from(session).ok()?;
        let body = (path, "", VariantDict::new(None)).to_variant();
        let method = (SHORTCUTS, "ConfigureShortcuts");
        bus::call(
            "org.freedesktop.portal.Desktop",
            bus::PORTAL_PATH,
            method,
            &body,
        )
        .ok()
    });
    if asked.is_some() {
        return;
    }
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let command: &[&str] = if desktop.split(':').any(|name| name == "KDE") {
        &["systemsettings", "kcm_keys"]
    } else {
        &[
            "gnome-control-center",
            "applications",
            papershot_core::brand::EDITION,
        ]
    };
    if let Err(error) = std::process::Command::new(command[0])
        .args(&command[1..])
        .spawn()
    {
        eprintln!("{}: {error}", command[0]);
    }
}

/// As the shortcuts specification of freedesktop.org writes it: `CTRL+ALT+5`.
fn trigger(binding: Binding) -> String {
    let Binding { key, modifiers } = binding;
    let held = [
        (modifiers.control, "CTRL"),
        (modifiers.alt, "ALT"),
        (modifiers.shift, "SHIFT"),
        (modifiers.meta, "LOGO"),
    ];
    let held = held.iter().filter(|(on, _)| *on).map(|(_, name)| *name);
    let key = keysym(key);
    held.chain([key.as_str()]).collect::<Vec<_>>().join("+")
}

/// The name of the X keysym on a US keyboard.
pub fn keysym(key: Key) -> String {
    use Key::*;
    let name = match key {
        NumpadAdd => "KP_Add",
        NumpadSubtract => "KP_Subtract",
        NumpadMultiply => "KP_Multiply",
        NumpadDivide => "KP_Divide",
        NumpadDecimal => "KP_Decimal",
        NumpadEnter => "KP_Enter",
        NumpadEqual => "KP_Equal",
        ArrowUp => "Up",
        ArrowDown => "Down",
        ArrowLeft => "Left",
        ArrowRight => "Right",
        PageUp => "Page_Up",
        PageDown => "Page_Down",
        Backspace => "BackSpace",
        Enter => "Return",
        Space => "space",
        PrintScreen => "Print",
        Backquote => "grave",
        Minus => "minus",
        Equal => "equal",
        BracketLeft => "bracketleft",
        BracketRight => "bracketright",
        Backslash => "backslash",
        IntlBackslash => "less",
        Semicolon => "semicolon",
        Quote => "apostrophe",
        Comma => "comma",
        Period => "period",
        Slash => "slash",
        _ => {
            // KeyA, Digit5, Numpad5, F5, Home …
            let name = format!("{key:?}");
            return if let Some(letter) = name.strip_prefix("Key") {
                letter.to_lowercase()
            } else if let Some(digit) = name.strip_prefix("Digit") {
                digit.into()
            } else if let Some(digit) = name.strip_prefix("Numpad") {
                format!("KP_{digit}")
            } else {
                name
            };
        }
    };
    name.into()
}

/// For the menu of the icon: `Control`, `Alt`, `5`. `ours`: where the system does not keep them.
pub fn menu_keys(action: &Action, ours: Option<Binding>) -> Vec<String> {
    if let Some(given) = given(action) {
        let keys = given.split('+').filter(|_| given != NOT_SET);
        let named = keys.map(|key| match key {
            "Ctrl" => "Control".to_owned(),
            "Meta" => "Super".to_owned(),
            key => key.to_owned(),
        });
        return named.collect();
    }
    let Some(binding) = ours else {
        return Vec::new();
    };
    let Binding { key, modifiers } = binding;
    let held = [
        (modifiers.control, "Control"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
        (modifiers.meta, "Super"),
    ];
    let held = held.iter().filter(|(on, _)| *on);
    let held = held.map(|(_, name)| (*name).to_owned());
    held.chain([key_label(key).to_owned()]).collect()
}
