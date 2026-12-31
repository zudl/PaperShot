use std::io;

use papershot_core::event::{Key, Modifiers};
use papershot_core::keymap::key_label;
use x11rb::protocol::xkb::{ConnectionExt as _, ID, KeySymMap, KeyType, MapPart};
use x11rb::protocol::xproto::Keycode;
use x11rb::rust_connection::RustConnection;
use xkbcommon::xkb::{self, Keysym, compose};

use super::desk::other;

const SHIFT: u32 = 1;
const CONTROL: u32 = 1 << 2;
const ALT: u32 = 1 << 3;
const SUPER: u32 = 1 << 6;

/// Of the state in an event. `AltGr` has a bit of its own.
pub fn modifiers(state: u32) -> Modifiers {
    Modifiers {
        shift: state & SHIFT != 0,
        control: state & CONTROL != 0,
        alt: state & ALT != 0,
        meta: state & SUPER != 0,
    }
}

/// The keymap of the server: under Wayland its root property names another one.
pub struct Layout {
    first: Keycode,
    types: Vec<KeyType>,
    keys: Vec<KeySymMap>,
}

impl Layout {
    pub fn load(conn: &RustConnection) -> io::Result<Self> {
        let all = MapPart::KEY_TYPES | MapPart::KEY_SYMS;
        let core = ID::USE_CORE_KBD.into();
        let none = MapPart::from(0_u8);
        let reply = conn
            .xkb_get_map(
                core,
                all,
                none,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0_u16.into(),
                0,
                0,
                0,
                0,
                0,
                0,
            )
            .map_err(other)?
            .reply()
            .map_err(other)?;
        Ok(Self {
            first: reply.first_key_sym,
            types: reply.map.types_rtrn.unwrap_or_default(),
            keys: reply.map.syms_rtrn.unwrap_or_default(),
        })
    }

    pub fn keysym(&self, code: Keycode, state: u32) -> Keysym {
        self.find(code, state).map_or(Keysym::NoSymbol, Keysym::new)
    }

    fn find(&self, code: Keycode, state: u32) -> Option<u32> {
        let key = self.keys.get(usize::from(code.checked_sub(self.first)?))?;
        let groups = usize::from(key.group_info & 0x0f);
        let group = (state >> 13 & 3) as usize;
        let group = group.checked_rem(groups)?;
        let kind = self.types.get(usize::from(key.kt_index[group]))?;
        let held = state as u16 & u16::from(kind.mods_mask);
        let mut levels = kind.map.iter();
        let level = levels.find(|entry| entry.active && u16::from(entry.mods_mask) == held);
        let level = level.map_or(0, |entry| usize::from(entry.level));
        key.syms
            .get(group * usize::from(key.width) + level)
            .copied()
    }
}

/// Dead keys and `Compose`.
pub struct Compose(Option<compose::State>);

impl Compose {
    pub fn new() -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()));
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        // The table of `C` has no dead keys.
        let table = [locale.unwrap_or_default(), "en_US.UTF-8".into()]
            .iter()
            .filter(|locale| !matches!(locale.to_str(), Some("" | "C" | "C.UTF-8" | "POSIX")))
            .find_map(|locale| {
                compose::Table::new_from_locale(&context, locale, compose::COMPILE_NO_FLAGS).ok()
            });
        Self(table.map(|table| compose::State::new(&table, compose::STATE_NO_FLAGS)))
    }

    pub fn reset(&mut self) {
        if let Some(state) = &mut self.0 {
            state.reset();
        }
    }

    /// What the key types; `None`: it is part of something longer.
    pub fn text(&mut self, sym: Keysym) -> Option<String> {
        if let Some(state) = &mut self.0 {
            // Shift leaves what was composed before it, which would come again.
            if matches!(state.feed(sym), compose::FeedResult::Ignored) {
                return Some(String::new());
            }
            match state.status() {
                compose::Status::Composing => return None,
                compose::Status::Composed => return state.utf8(),
                compose::Status::Cancelled => return Some(String::new()),
                compose::Status::Nothing => {}
            }
        }
        let text = xkb::keysym_to_utf8(sym);
        Some(text.chars().filter(|char| !char.is_control()).collect())
    }
}

/// Of `Event::KeyDown`.
pub fn sign(key: Key, sym: Keysym, held: Modifiers) -> Option<Key> {
    // A French `-` is on that of 6, which has a chord of its own.
    if !held.control || held.alt || held.meta || key_label(key).parse::<u8>().is_ok() {
        return None;
    }
    match sym {
        Keysym::plus | Keysym::equal => Some(Key::Equal),
        Keysym::minus => Some(Key::Minus),
        _ => None,
    }
}

/// `None`: a key without a name in `Key`.
pub fn key(code: Keycode) -> Option<Key> {
    use Key::*;
    // The codes of the kernel, 8 lower than those of X11.
    Some(match code.checked_sub(8)? {
        1 => Escape,
        2 => Digit1,
        3 => Digit2,
        4 => Digit3,
        5 => Digit4,
        6 => Digit5,
        7 => Digit6,
        8 => Digit7,
        9 => Digit8,
        10 => Digit9,
        11 => Digit0,
        12 => Minus,
        13 => Equal,
        14 => Backspace,
        15 => Tab,
        16 => KeyQ,
        17 => KeyW,
        18 => KeyE,
        19 => KeyR,
        20 => KeyT,
        21 => KeyY,
        22 => KeyU,
        23 => KeyI,
        24 => KeyO,
        25 => KeyP,
        26 => BracketLeft,
        27 => BracketRight,
        28 => Enter,
        30 => KeyA,
        31 => KeyS,
        32 => KeyD,
        33 => KeyF,
        34 => KeyG,
        35 => KeyH,
        36 => KeyJ,
        37 => KeyK,
        38 => KeyL,
        39 => Semicolon,
        40 => Quote,
        41 => Backquote,
        43 => Backslash,
        44 => KeyZ,
        45 => KeyX,
        46 => KeyC,
        47 => KeyV,
        48 => KeyB,
        49 => KeyN,
        50 => KeyM,
        51 => Comma,
        52 => Period,
        53 => Slash,
        55 => NumpadMultiply,
        57 => Space,
        59 => F1,
        60 => F2,
        61 => F3,
        62 => F4,
        63 => F5,
        64 => F6,
        65 => F7,
        66 => F8,
        67 => F9,
        68 => F10,
        71 => Numpad7,
        72 => Numpad8,
        73 => Numpad9,
        74 => NumpadSubtract,
        75 => Numpad4,
        76 => Numpad5,
        77 => Numpad6,
        78 => NumpadAdd,
        79 => Numpad1,
        80 => Numpad2,
        81 => Numpad3,
        82 => Numpad0,
        83 => NumpadDecimal,
        86 => IntlBackslash,
        87 => F11,
        88 => F12,
        96 => NumpadEnter,
        98 => NumpadDivide,
        99 => PrintScreen,
        102 => Home,
        103 => ArrowUp,
        104 => PageUp,
        105 => ArrowLeft,
        106 => ArrowRight,
        107 => End,
        108 => ArrowDown,
        109 => PageDown,
        110 => Insert,
        111 => Delete,
        117 => NumpadEqual,
        183 => F13,
        184 => F14,
        185 => F15,
        186 => F16,
        187 => F17,
        188 => F18,
        189 => F19,
        190 => F20,
        191 => F21,
        192 => F22,
        193 => F23,
        194 => F24,
        _ => return None,
    })
}
