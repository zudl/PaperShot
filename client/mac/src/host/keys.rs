use objc2_app_kit::{NSEvent, NSEventModifierFlags};
use papershot_core::event::{Key, Modifiers};
use papershot_core::keymap::key_label;

/// Virtual key codes of `Carbon/HIToolbox/Events.h`.
const KEY_CODES: [(u16, Key); 100] = [
    (0x00, Key::KeyA),
    (0x0B, Key::KeyB),
    (0x08, Key::KeyC),
    (0x02, Key::KeyD),
    (0x0E, Key::KeyE),
    (0x03, Key::KeyF),
    (0x05, Key::KeyG),
    (0x04, Key::KeyH),
    (0x22, Key::KeyI),
    (0x26, Key::KeyJ),
    (0x28, Key::KeyK),
    (0x25, Key::KeyL),
    (0x2E, Key::KeyM),
    (0x2D, Key::KeyN),
    (0x1F, Key::KeyO),
    (0x23, Key::KeyP),
    (0x0C, Key::KeyQ),
    (0x0F, Key::KeyR),
    (0x01, Key::KeyS),
    (0x11, Key::KeyT),
    (0x20, Key::KeyU),
    (0x09, Key::KeyV),
    (0x0D, Key::KeyW),
    (0x07, Key::KeyX),
    (0x10, Key::KeyY),
    (0x06, Key::KeyZ),
    (0x1D, Key::Digit0),
    (0x12, Key::Digit1),
    (0x13, Key::Digit2),
    (0x14, Key::Digit3),
    (0x15, Key::Digit4),
    (0x17, Key::Digit5),
    (0x16, Key::Digit6),
    (0x1A, Key::Digit7),
    (0x1C, Key::Digit8),
    (0x19, Key::Digit9),
    (0x7A, Key::F1),
    (0x78, Key::F2),
    (0x63, Key::F3),
    (0x76, Key::F4),
    (0x60, Key::F5),
    (0x61, Key::F6),
    (0x62, Key::F7),
    (0x64, Key::F8),
    (0x65, Key::F9),
    (0x6D, Key::F10),
    (0x67, Key::F11),
    (0x6F, Key::F12),
    (0x69, Key::F13),
    (0x6B, Key::F14),
    (0x71, Key::F15),
    (0x6A, Key::F16),
    (0x40, Key::F17),
    (0x4F, Key::F18),
    (0x50, Key::F19),
    (0x5A, Key::F20),
    (0x52, Key::Numpad0),
    (0x53, Key::Numpad1),
    (0x54, Key::Numpad2),
    (0x55, Key::Numpad3),
    (0x56, Key::Numpad4),
    (0x57, Key::Numpad5),
    (0x58, Key::Numpad6),
    (0x59, Key::Numpad7),
    (0x5B, Key::Numpad8),
    (0x5C, Key::Numpad9),
    (0x45, Key::NumpadAdd),
    (0x4E, Key::NumpadSubtract),
    (0x43, Key::NumpadMultiply),
    (0x4B, Key::NumpadDivide),
    (0x41, Key::NumpadDecimal),
    (0x4C, Key::NumpadEnter),
    (0x51, Key::NumpadEqual),
    (0x7E, Key::ArrowUp),
    (0x7D, Key::ArrowDown),
    (0x7B, Key::ArrowLeft),
    (0x7C, Key::ArrowRight),
    (0x73, Key::Home),
    (0x77, Key::End),
    (0x74, Key::PageUp),
    (0x79, Key::PageDown),
    (0x72, Key::Insert),
    (0x75, Key::Delete),
    (0x33, Key::Backspace),
    (0x24, Key::Enter),
    (0x35, Key::Escape),
    (0x31, Key::Space),
    (0x30, Key::Tab),
    (0x32, Key::Backquote),
    (0x1B, Key::Minus),
    (0x18, Key::Equal),
    (0x21, Key::BracketLeft),
    (0x1E, Key::BracketRight),
    (0x2A, Key::Backslash),
    (0x0A, Key::IntlBackslash),
    (0x29, Key::Semicolon),
    (0x27, Key::Quote),
    (0x2B, Key::Comma),
    (0x2F, Key::Period),
    (0x2C, Key::Slash),
];

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    safe fn LMGetKbdType() -> u8;
    safe fn KBGetLayoutType(keyboard: i16) -> u32;
}

/// `None`: a key without a name in `Key`.
pub fn key(event: &NSEvent) -> Option<Key> {
    let code = event.keyCode();
    let key = KEY_CODES.iter().find(|(known, _)| *known == code)?.1;
    Some(as_on_keyboard(key))
}

/// Of `Event::KeyDown`.
pub fn sign(event: &NSEvent) -> Option<Key> {
    let Modifiers {
        meta, control, alt, ..
    } = modifiers(event);
    // A French `-` is on that of 6, which has a chord of its own.
    let digit = key(event).is_some_and(|key| key_label(key).parse::<u8>().is_ok());
    if !meta || control || alt || digit {
        return None;
    }
    match event.charactersIgnoringModifiers()?.to_string().as_str() {
        "+" | "=" => Some(Key::Equal),
        "-" => Some(Key::Minus),
        _ => None,
    }
}

/// Virtual key code of `key`; `None`: a Mac keyboard has no such key.
pub fn code(key: Key) -> Option<u16> {
    let key = as_on_keyboard(key);
    Some(KEY_CODES.iter().find(|(_, known)| *known == key)?.0)
}

/// ISO keyboards report these two in each other's place.
fn as_on_keyboard(key: Key) -> Key {
    const ISO: u32 = u32::from_be_bytes(*b"ISO ");
    let iso = || KBGetLayoutType(LMGetKbdType().into()) == ISO;
    match key {
        Key::Backquote if iso() => Key::IntlBackslash,
        Key::IntlBackslash if iso() => Key::Backquote,
        key => key,
    }
}

pub fn modifiers(event: &NSEvent) -> Modifiers {
    of_flags(event.modifierFlags())
}

/// Down now, whatever the events say.
pub fn held() -> Modifiers {
    of_flags(NSEvent::modifierFlags_class())
}

fn of_flags(flags: NSEventModifierFlags) -> Modifiers {
    Modifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        control: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        meta: flags.contains(NSEventModifierFlags::Command),
    }
}
