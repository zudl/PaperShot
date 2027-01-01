//! Global shortcuts. Carbon is the only API for them that needs no Accessibility permission.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut, with_exposed_provenance_mut};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSEventTrackingRunLoopMode, NSMenu, NSMenuDidBeginTrackingNotification,
    NSMenuDidEndTrackingNotification,
};
use objc2_core_foundation::{CFRunLoop, CFRunLoopActivity, CFRunLoopObserver};
use objc2_foundation::{NSNotification, NSNotificationCenter};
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

const KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const HOTKEY_DOWN: u32 = 5;
const HOTKEY_EVENTS: [EventTypeSpec; 2] = [
    EventTypeSpec {
        class: KEYBOARD,
        kind: HOTKEY_DOWN,
    },
    EventTypeSpec {
        class: KEYBOARD,
        kind: 6,
    },
];

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C-unwind" {
    fn GetEventDispatcherTarget() -> *mut c_void;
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
    fn GetMainEventQueue() -> *mut c_void;
    fn FindSpecificEventInQueue(
        queue: *mut c_void,
        matches: unsafe extern "C-unwind" fn(*mut c_void, *mut c_void) -> u8,
        data: *mut c_void,
    ) -> *mut c_void;
    fn RemoveEventFromQueue(queue: *mut c_void, event: *mut c_void) -> i32;
    fn RetainEvent(event: *mut c_void) -> *mut c_void;
    fn SendEventToEventTarget(event: *mut c_void, target: *mut c_void) -> i32;
    fn GetEventClass(event: *mut c_void) -> u32;
    fn GetEventKind(event: *mut c_void) -> u32;
    fn ReleaseEvent(event: *mut c_void);
}

thread_local! {
    static MENU: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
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
                GetEventDispatcherTarget(),
                EXCLUSIVE,
                &mut registered,
            )
        };
        (status == 0).then(|| Self(registered))
    }
}

pub fn tracking_menu() -> bool {
    MENU.with_borrow(Option::is_some)
}

pub fn dismiss_menu() {
    let menu = MENU.with_borrow(Clone::clone);
    if let Some(menu) = menu {
        menu.cancelTrackingWithoutAnimation();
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
    unsafe {
        InstallEventHandler(
            GetEventDispatcherTarget(),
            handle,
            1,
            HOTKEY_EVENTS.as_ptr(),
            with_exposed_provenance_mut(pressed as usize),
            null_mut(),
        );
    }
    track_menus();
}

unsafe extern "C-unwind" fn is_hotkey(event: *mut c_void, _: *mut c_void) -> u8 {
    let (class, kind) = unsafe { (GetEventClass(event), GetEventKind(event)) };
    HOTKEY_EVENTS
        .iter()
        .any(|hotkey| (hotkey.class, hotkey.kind) == (class, kind))
        .into()
}

fn track_menus() {
    let center = NSNotificationCenter::defaultCenter();
    unsafe {
        for (notification, opening) in [
            (NSMenuDidBeginTrackingNotification, true),
            (NSMenuDidEndTrackingNotification, false),
        ] {
            let track = RcBlock::new(move |note: NonNull<NSNotification>| {
                let Some(menu) = note
                    .as_ref()
                    .object()
                    .and_then(|object| object.downcast::<NSMenu>().ok())
                else {
                    return;
                };
                MENU.with_borrow_mut(|tracked| {
                    if opening && tracked.is_none() {
                        *tracked = Some(menu);
                    } else if !opening && tracked.as_ref().is_some_and(|active| **active == *menu) {
                        *tracked = None;
                    }
                });
            });
            center.addObserverForName_object_queue_usingBlock(
                Some(notification),
                None,
                None,
                &track,
            );
        }
        let take = RcBlock::new(move |_, _| {
            // AppKit leaves the registered hotkeys queued until its menu loop exits.
            // `ReceiveNextEvent` would also take in the mouse events that wake that loop.
            let queue = GetMainEventQueue();
            while tracking_menu() {
                let event = FindSpecificEventInQueue(queue, is_hotkey, null_mut());
                if event.is_null() {
                    break;
                }
                RetainEvent(event);
                if RemoveEventFromQueue(queue, event) != 0 {
                    ReleaseEvent(event);
                    break;
                }
                if GetEventKind(event) == HOTKEY_DOWN {
                    SendEventToEventTarget(event, GetEventDispatcherTarget());
                }
                ReleaseEvent(event);
            }
        });
        if let Some(observer) = CFRunLoopObserver::with_handler(
            None,
            CFRunLoopActivity::BeforeSources.0,
            true,
            0,
            Some(&take),
        ) {
            CFRunLoop::main()
                .expect("main run loop")
                .add_observer(Some(&observer), Some(NSEventTrackingRunLoopMode.as_ref()));
        }
    }
}
