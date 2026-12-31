use std::cell::Cell;

use papershot_core::event::{Key, Modifiers};
use papershot_core::keymap::Binding;
use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result};

pub(super) fn register(window: HWND, id: i32, binding: Binding) -> Result<()> {
    let flags = modifier_flags(binding.modifiers) | MOD_NOREPEAT;
    let key = virtual_key(binding.key)
        .ok_or_else(|| Error::new(E_INVALIDARG, "Key cannot be registered on Windows"))?;
    unsafe { RegisterHotKey(Some(window), id, flags, key) }
}

fn modifier_flags(m: Modifiers) -> HOT_KEY_MODIFIERS {
    let mut flags = HOT_KEY_MODIFIERS::default();
    for (held, flag) in [
        (m.control, MOD_CONTROL),
        (m.alt, MOD_ALT),
        (m.shift, MOD_SHIFT),
        (m.meta, MOD_WIN),
    ] {
        if held {
            flags |= flag;
        }
    }
    flags
}

pub(super) fn virtual_key(key: Key) -> Option<u32> {
    use Key::*;
    let letters = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    let digits = [
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    ];
    if let Some(index) = letters.iter().position(|&letter| letter == key) {
        return Some(u32::from(b'A') + index as u32);
    }
    if let Some(index) = digits.iter().position(|&digit| digit == key) {
        return Some(u32::from(b'0') + index as u32);
    }
    let virtual_key = match key {
        Backquote => VK_OEM_3,
        Minus => VK_OEM_MINUS,
        Equal => VK_OEM_PLUS,
        BracketLeft => VK_OEM_4,
        BracketRight => VK_OEM_6,
        Backslash => VK_OEM_5,
        IntlBackslash => VK_OEM_102,
        Semicolon => VK_OEM_1,
        Quote => VK_OEM_7,
        Comma => VK_OEM_COMMA,
        Period => VK_OEM_PERIOD,
        Slash => VK_OEM_2,
        Escape => VK_ESCAPE,
        F1 => VK_F1,
        F2 => VK_F2,
        F3 => VK_F3,
        F4 => VK_F4,
        F5 => VK_F5,
        F6 => VK_F6,
        F7 => VK_F7,
        F8 => VK_F8,
        F9 => VK_F9,
        F10 => VK_F10,
        F11 => VK_F11,
        F12 => VK_F12,
        F13 => VK_F13,
        F14 => VK_F14,
        F15 => VK_F15,
        F16 => VK_F16,
        F17 => VK_F17,
        F18 => VK_F18,
        F19 => VK_F19,
        F20 => VK_F20,
        F21 => VK_F21,
        F22 => VK_F22,
        F23 => VK_F23,
        F24 => VK_F24,
        PrintScreen => VK_SNAPSHOT,
        Numpad0 => VK_NUMPAD0,
        Numpad1 => VK_NUMPAD1,
        Numpad2 => VK_NUMPAD2,
        Numpad3 => VK_NUMPAD3,
        Numpad4 => VK_NUMPAD4,
        Numpad5 => VK_NUMPAD5,
        Numpad6 => VK_NUMPAD6,
        Numpad7 => VK_NUMPAD7,
        Numpad8 => VK_NUMPAD8,
        Numpad9 => VK_NUMPAD9,
        NumpadAdd => VK_ADD,
        NumpadSubtract => VK_SUBTRACT,
        NumpadMultiply => VK_MULTIPLY,
        NumpadDivide => VK_DIVIDE,
        NumpadDecimal => VK_DECIMAL,
        Enter => VK_RETURN,
        Space => VK_SPACE,
        Tab => VK_TAB,
        Backspace => VK_BACK,
        ArrowUp => VK_UP,
        ArrowDown => VK_DOWN,
        ArrowLeft => VK_LEFT,
        ArrowRight => VK_RIGHT,
        Home => VK_HOME,
        End => VK_END,
        PageUp => VK_PRIOR,
        PageDown => VK_NEXT,
        Insert => VK_INSERT,
        Delete => VK_DELETE,
        _ => return None,
    };
    Some(virtual_key.0.into())
}

pub(super) fn held() -> Modifiers {
    let down = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(key.0.into()) < 0 };
    Modifiers {
        shift: down(VK_SHIFT),
        control: down(VK_CONTROL),
        alt: down(VK_MENU),
        meta: down(VK_LWIN) || down(VK_RWIN),
    }
}

thread_local! {
    static LISTENER: Cell<Option<HWND>> = const { Cell::new(None) };
}

pub(super) struct Listener(HHOOK);

impl Listener {
    pub(super) fn start(window: HWND) -> Result<Self> {
        let handle = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(listen),
                Some(GetModuleHandleW(None)?.into()),
                0,
            )?
        };
        LISTENER.set(Some(window));
        Ok(Self(handle))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        LISTENER.set(None);
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

unsafe extern "system" fn listen(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32
            && matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN)
            && let Some(window) = LISTENER.get()
            && GetForegroundWindow() == window
        {
            let key = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            if !matches!(
                VIRTUAL_KEY(key.vkCode as u16),
                VK_SHIFT
                    | VK_LSHIFT
                    | VK_RSHIFT
                    | VK_CONTROL
                    | VK_LCONTROL
                    | VK_RCONTROL
                    | VK_MENU
                    | VK_LMENU
                    | VK_RMENU
                    | VK_LWIN
                    | VK_RWIN
            ) {
                // RegisterHotKey consumes the chord before the focused window receives it.
                let scan = key.scanCode
                    | if key.flags.contains(LLKHF_EXTENDED) {
                        0x100
                    } else {
                        0
                    };
                let flags = modifier_flags(held());
                if PostMessageW(
                    Some(window),
                    crate::host::SHORTCUT_KEY,
                    WPARAM(key.vkCode as usize | (flags.0 as usize) << 16),
                    LPARAM((scan as isize) << 16 | 1),
                )
                .is_ok()
                {
                    return LRESULT(1);
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}
