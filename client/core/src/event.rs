use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::geometry::{Point, Size};

/// Physical key, named as in W3C `KeyboardEvent.code`; the names are stored in `settings.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Key {
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadAdd,
    NumpadSubtract,
    NumpadMultiply,
    NumpadDivide,
    NumpadDecimal,
    NumpadEnter,
    NumpadEqual,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    Backspace,
    Enter,
    Escape,
    Space,
    Tab,
    PrintScreen,
    Backquote,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    IntlBackslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    /// `⌥` on macOS.
    pub alt: bool,
    /// `⌘` on macOS, the Windows key on Windows.
    pub meta: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Primary,
    Secondary,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub size: Size,
    /// Physical pixels per logical one.
    pub scale: f64,
    pub dark: bool,
}

/// Until the shell sends the real one.
impl Default for View {
    fn default() -> Self {
        Self {
            size: Size::default(),
            scale: 1.0,
            dark: false,
        }
    }
}

/// Logical: a press that moves less is a click.
pub const DRAG_THRESHOLD: f64 = 3.0;

/// Positions are relative to the surface.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Precedes the first paint; repeated on every change.
    View(View),
    PointerMove {
        at: Point,
        modifiers: Modifiers,
    },
    PointerDown {
        at: Point,
        button: Button,
        /// 2 for the second press of a double click.
        clicks: u32,
        modifiers: Modifiers,
    },
    /// Follows every `PointerDown`, outside the surface too.
    PointerUp {
        at: Point,
        button: Button,
        modifiers: Modifiers,
    },
    PointerLeave,
    /// Positive `delta` moves the content right and down.
    Scroll {
        at: Point,
        delta: Point,
        modifiers: Modifiers,
        /// Of the wheel of a mouse, turned away from the user; `None`: fingers.
        notches: Option<f64>,
    },
    /// Two fingers of a trackpad apart or together, times what it was.
    Pinch {
        at: Point,
        factor: f64,
    },
    KeyDown {
        key: Key,
        repeat: bool,
        modifiers: Modifiers,
        /// With `⌘` or `Ctrl`: the key that has this sign on a US layout, `=` for `+`, or `-`. A
        /// German `+` is on the key of `]`.
        sign: Option<Key>,
    },
    KeyUp {
        key: Key,
        modifiers: Modifiers,
    },
    Modifiers(Modifiers),
    /// An action of the keymap, chosen in the menu of the application.
    Perform(&'static str),
    /// The window got or lost the keyboard. `false` also comes before the user closes it, and
    /// releases every held key and modifier.
    Focus(bool),
    /// Whole content of the open text field, after each change. Chords with a non-Shift modifier,
    /// `Escape` and `Enter` without Shift arrive as `KeyDown` instead, and in a single-line field
    /// `Tab`, `ArrowUp` and `ArrowDown` too. The field keeps the chords that edit text: select all,
    /// paste, cut and copy of a selection; on macOS also `⌥` alone and `⌘` with `ArrowLeft`,
    /// `ArrowRight` and `Backspace`.
    Text(String),
    /// Answers `Effect::Menu` with the index of the item; `None` = dismissed.
    Menu(Option<usize>),
    DragEnd {
        dropped: bool,
    },
    /// Answers `Effect::Copy` only when it failed; the effects returned after it are dropped, so
    /// `Close` after `Copy` leaves the surface open to say so.
    CopyFailed,
    Wake,
    /// Answers `Effect::Animate`, with the time since the last frame. `Duration::MAX` ends every
    /// movement at once: the user has switched animations off.
    Frame(Duration),
}
