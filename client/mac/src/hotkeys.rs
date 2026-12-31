//! Global shortcuts. Carbon is the only API for them that needs no Accessibility permission.

use std::ffi::c_void;
use std::ptr::{null_mut, with_exposed_provenance_mut};

use papershot_core::keymap::Binding;

use crate::host::keys;

#[repr(C)]
#[derive(Default)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

type Handler = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C-unwind" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        types: usize,
        list: *const EventTypeSpec,
        data: *mut c_void,
        installed: *mut *mut c_void,
    ) -> i32;
    fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        kind: u32,
        actual_kind: *mut u32,
        size: usize,
        actual_size: *mut usize,
        value: *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyID,
        target: *mut c_void,
        options: u32,
        registered: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(registered: *mut c_void) -> i32;
}

pub struct Hotkey(*mut c_void);

impl Hotkey {
    /// Takes the chord from applications that hold it the ordinary way. `None`: another one has it
    /// exclusively, or the keyboard has no such key.
    pub fn register(id: u32, binding: Binding) -> Option<Self> {
        const EXCLUSIVE: u32 = 1;
        let held = binding.modifiers;
        let modifiers = [
            (held.meta, 0x100),
            (held.shift, 0x200),
            (held.alt, 0x800),
            (held.control, 0x1000),
        ];
        let modifiers = modifiers
            .iter()
            .filter(|(held, _)| *held)
            .map(|(_, bit)| bit);
        let id = EventHotKeyID { signature: 0, id };
        let mut registered = null_mut();
        let status = unsafe {
            RegisterEventHotKey(
                keys::code(binding.key)?.into(),
                modifiers.sum(),
                id,
                GetApplicationEventTarget(),
                EXCLUSIVE,
                &mut registered,
            )
        };
        (status == 0).then(|| Self(registered))
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        unsafe { UnregisterEventHotKey(self.0) };
    }
}

/// `pressed` gets the id of every registered shortcut, on the main thread. Call once.
pub fn listen(pressed: fn(u32)) {
    unsafe extern "C-unwind" fn handle(
        _: *mut c_void,
        event: *mut c_void,
        data: *mut c_void,
    ) -> i32 {
        const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
        const HOT_KEY_ID: u32 = u32::from_be_bytes(*b"hkid");
        let mut id = EventHotKeyID::default();
        let status = unsafe {
            GetEventParameter(
                event,
                DIRECT_OBJECT,
                HOT_KEY_ID,
                null_mut(),
                size_of::<EventHotKeyID>(),
                null_mut(),
                (&raw mut id).cast(),
            )
        };
        if status == 0 {
            // `data` is the `pressed` given to `listen`.
            let pressed: fn(u32) = unsafe { std::mem::transmute(data) };
            pressed(id.id);
        }
        status
    }
    let pressed_event = EventTypeSpec {
        class: u32::from_be_bytes(*b"keyb"),
        kind: 5,
    };
    unsafe {
        InstallEventHandler(
            GetApplicationEventTarget(),
            handle,
            1,
            &pressed_event,
            with_exposed_provenance_mut(pressed as usize),
            null_mut(),
        );
    }
}
