use papershot_core::event::{Event, Key, Modifiers};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Default)]
pub(super) struct Keyboard {
    synthetic_control: bool,
    previous: Modifiers,
    /// Pressed in this window.
    pressed: Vec<Key>,
}

impl Keyboard {
    pub fn modifiers(&self) -> Modifiers {
        let held = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) < 0 };
        Modifiers {
            shift: held(VK_SHIFT),
            control: held(VK_RCONTROL) || (held(VK_LCONTROL) && !self.synthetic_control),
            alt: held(VK_LMENU) || (held(VK_RMENU) && !self.synthetic_control),
            meta: held(VK_LWIN) || held(VK_RWIN),
        }
    }

    pub fn key(&mut self, message: u32, virtual_key: WPARAM, bits: LPARAM) -> Option<Event> {
        let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
        let scan = (bits.0 >> 16) & 0x1ff;
        let scan = if scan == 0 {
            let mapped = unsafe { MapVirtualKeyW(virtual_key.0 as u32, MAPVK_VK_TO_VSC_EX) };
            (mapped & 0xff) as isize | if mapped >> 8 == 0xe0 { 0x100 } else { 0 }
        } else {
            scan
        };
        if scan == 0x01d {
            if down && bits.0 & (1 << 30) == 0 {
                let mut next = MSG::default();
                // AltGr inserts a left-Control press in front of right Alt with the same timestamp.
                self.synthetic_control = unsafe {
                    PeekMessageW(&mut next, None, WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE).as_bool()
                        && matches!(next.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                        && (next.lParam.0 >> 16) & 0x1ff == 0x138
                        && next.time == GetMessageTime() as u32
                };
            } else if !down {
                self.synthetic_control = false;
            }
        }
        let modifiers = self.modifiers();
        if let Some(key) = physical_key(scan, virtual_key) {
            let repeat = bits.0 & (1 << 30) != 0;
            let own = self.pressed.contains(&key);
            if !down {
                self.pressed.retain(|pressed| *pressed != key);
                return own.then_some(Event::KeyUp { key, modifiers });
            }
            if !own && repeat {
                // Held since before the window had the keyboard, as that of a shortcut.
                return None;
            }
            if !own {
                self.pressed.push(key);
            }
            let chord = modifiers.control && !modifiers.alt && !modifiers.meta;
            let sign = match VIRTUAL_KEY(virtual_key.0 as u16) {
                VK_OEM_PLUS => Some(Key::Equal),
                VK_OEM_MINUS => Some(Key::Minus),
                _ => None,
            };
            Some(Event::KeyDown {
                key,
                repeat,
                modifiers,
                sign: sign.filter(|_| chord),
            })
        } else if self.previous != modifiers {
            self.previous = modifiers;
            Some(Event::Modifiers(modifiers))
        } else {
            None
        }
    }
}

fn physical_key(scan: isize, virtual_key: WPARAM) -> Option<Key> {
    use Key::*;
    Some(match scan {
        0x001 => Escape,
        0x002 => Digit1,
        0x003 => Digit2,
        0x004 => Digit3,
        0x005 => Digit4,
        0x006 => Digit5,
        0x007 => Digit6,
        0x008 => Digit7,
        0x009 => Digit8,
        0x00a => Digit9,
        0x00b => Digit0,
        0x00c => Minus,
        0x00d => Equal,
        0x00e => Backspace,
        0x00f => Tab,
        0x010 => KeyQ,
        0x011 => KeyW,
        0x012 => KeyE,
        0x013 => KeyR,
        0x014 => KeyT,
        0x015 => KeyY,
        0x016 => KeyU,
        0x017 => KeyI,
        0x018 => KeyO,
        0x019 => KeyP,
        0x01a => BracketLeft,
        0x01b => BracketRight,
        0x01c => Enter,
        0x01e => KeyA,
        0x01f => KeyS,
        0x020 => KeyD,
        0x021 => KeyF,
        0x022 => KeyG,
        0x023 => KeyH,
        0x024 => KeyJ,
        0x025 => KeyK,
        0x026 => KeyL,
        0x027 => Semicolon,
        0x028 => Quote,
        0x029 => Backquote,
        0x02b => Backslash,
        0x02c => KeyZ,
        0x02d => KeyX,
        0x02e => KeyC,
        0x02f => KeyV,
        0x030 => KeyB,
        0x031 => KeyN,
        0x032 => KeyM,
        0x033 => Comma,
        0x034 => Period,
        0x035 => Slash,
        0x037 => NumpadMultiply,
        0x039 => Space,
        0x03b => F1,
        0x03c => F2,
        0x03d => F3,
        0x03e => F4,
        0x03f => F5,
        0x040 => F6,
        0x041 => F7,
        0x042 => F8,
        0x043 => F9,
        0x044 => F10,
        0x057 => F11,
        0x058 => F12,
        0x064 => F13,
        0x065 => F14,
        0x066 => F15,
        0x067 => F16,
        0x068 => F17,
        0x069 => F18,
        0x06a => F19,
        0x06b => F20,
        0x06c => F21,
        0x06d => F22,
        0x06e => F23,
        0x076 => F24,
        0x047 => Numpad7,
        0x048 => Numpad8,
        0x049 => Numpad9,
        0x04a => NumpadSubtract,
        0x04b => Numpad4,
        0x04c => Numpad5,
        0x04d => Numpad6,
        0x04e => NumpadAdd,
        0x04f => Numpad1,
        0x050 => Numpad2,
        0x051 => Numpad3,
        0x052 => Numpad0,
        0x053 => NumpadDecimal,
        0x056 => IntlBackslash,
        0x059 => NumpadEqual,
        0x11c => NumpadEnter,
        0x135 => NumpadDivide,
        0x137 => PrintScreen,
        0x147 => Home,
        0x148 => ArrowUp,
        0x149 => PageUp,
        0x14b => ArrowLeft,
        0x14d => ArrowRight,
        0x14f => End,
        0x150 => ArrowDown,
        0x151 => PageDown,
        0x152 => Insert,
        0x153 => Delete,
        _ if virtual_key.0 == usize::from(VK_SNAPSHOT.0) => PrintScreen,
        _ => return None,
    })
}
