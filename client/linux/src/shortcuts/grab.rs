//! Global shortcuts of an X11 session, on a connection of their own.

use std::io;
use std::os::fd::AsRawFd;
use std::rc::Rc;

use glib::{ControlFlow, IOCondition, SourceId};
use papershot_core::keymap::Binding;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConnectionExt, GrabMode, ModMask};
use x11rb::rust_connection::RustConnection;

/// Caps Lock and Num Lock are modifiers too: the shortcut works with each of them.
const LOCKS: [u16; 4] = [0, 1 << 1, 1 << 4, 1 << 1 | 1 << 4];

pub struct Grab {
    source: Option<SourceId>,
}

impl Grab {
    /// `None`: another program has it, or there is no such key.
    pub fn new(binding: Binding, pressed: impl Fn() + 'static) -> Option<Self> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots[screen].root;
        let key = keycode(&connection, binding)?;
        let held = binding.modifiers;
        let masks = [
            (held.control, ModMask::CONTROL),
            (held.alt, ModMask::M1),
            (held.shift, ModMask::SHIFT),
            (held.meta, ModMask::M4),
        ];
        let on = masks.iter().filter(|(on, _)| *on);
        let mask = on.fold(ModMask::from(0u16), |all, (_, one)| all | *one);
        for lock in LOCKS {
            let (own, how) = (mask | ModMask::from(lock), GrabMode::ASYNC);
            let grabbed = connection.grab_key(false, root, own, key, how, how).ok()?;
            grabbed.check().ok()?;
        }
        let descriptor = connection.stream().as_raw_fd();
        let connection = Rc::new(connection);
        let source = glib_unix::unix_fd_add_local(descriptor, IOCondition::IN, move |_, _| {
            let held = read(&connection);
            match held {
                Ok(count) => (0..count).for_each(|_| pressed()),
                Err(_) => return ControlFlow::Break,
            }
            ControlFlow::Continue
        });
        Some(Self {
            source: Some(source),
        })
    }
}

impl Drop for Grab {
    /// The connection goes with the source, and the grab with the connection.
    fn drop(&mut self) {
        if let Some(source) = self.source.take() {
            source.remove();
        }
    }
}

/// How often it was pressed. A held key repeats as a release and a press at one time.
fn read(connection: &RustConnection) -> io::Result<usize> {
    let mut presses = 0;
    let mut released = None;
    while let Some(event) = connection.poll_for_event().map_err(io::Error::other)? {
        match event {
            Event::KeyRelease(event) => released = Some(event.time),
            Event::KeyPress(event) if released != Some(event.time) => presses += 1,
            _ => {}
        }
    }
    Ok(presses)
}

fn keycode(connection: &RustConnection, binding: Binding) -> Option<u8> {
    let wanted = xkbcommon::xkb::keysym_from_name(
        &super::keysym(binding.key),
        xkbcommon::xkb::KEYSYM_NO_FLAGS,
    );
    let setup = connection.setup();
    let first = setup.min_keycode;
    let count = setup.max_keycode - first + 1;
    let map = connection.get_keyboard_mapping(first, count).ok()?;
    let map = map.reply().ok()?;
    let each = usize::from(map.keysyms_per_keycode);
    let mut keys = map.keysyms.chunks(each);
    let at = keys.position(|symbols| symbols.contains(&wanted.raw()))?;
    Some(first + at as u8)
}
