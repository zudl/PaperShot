mod field;
pub mod front;
pub mod keys;
mod scene;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null_mut};
use std::rc::{self, Rc};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSBackingStoreType,
    NSColor, NSColorSpace, NSCursor, NSCursorFrameResizeDirections, NSCursorFrameResizePosition,
    NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource,
    NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSGraphicsContext, NSMenu, NSMenuItem,
    NSPanel, NSPasteboard, NSPasteboardItem, NSPasteboardItemDataProvider, NSPasteboardTypeFileURL,
    NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardWriting,
    NSScreenSaverWindowLevel, NSStatusWindowLevel, NSTitlebarSeparatorStyle, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSViewLayerContentsRedrawPolicy, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowDelegate, NSWindowDepth,
    NSWindowOrderingMode, NSWindowStyleMask, NSWindowTitleVisibility, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CFType};
use objc2_core_graphics::CGContext;
use objc2_foundation::{
    NSArray, NSData, NSNotification, NSObject, NSObjectNSDelayedPerforming, NSObjectProtocol,
    NSPoint, NSProcessInfo, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSURL,
    NSUserDefaults, ns_string,
};
use objc2_quartz_core::{CADisplayLink, CALayer};
use papershot_core::ear;
use papershot_core::event::{Button, Event, Key, Modifiers, View};
use papershot_core::geometry::{Point, Rect, Size};
use papershot_core::surface::{Clip, Cursor, Effect, Menu, Plates, Surface, Window};

use crate::canvas::{CgCanvas, CoreText, Picture};
use crate::capture::writer::clipboard_tiff;
use field::Field;
use front::{OrdinaryWindow, give_keyboard, is_active};
use scene::Scene;

pub enum Kind<'a> {
    /// Borderless, above everything; takes the keyboard while the active application stays active.
    /// The window is of `overlay_window`.
    Overlay(Retained<NSWindow>),
    /// Borderless, above other windows on every space; never takes the keyboard.
    Panel,
    Window {
        title: &'a str,
    },
    /// The surface reaches under the title bar and paints its own title row there.
    Capture {
        title: &'a str,
    },
    /// Borderless, beside this window and with it; never takes the keyboard.
    Tab(&'a NSWindow),
}

/// An open surface. Does not keep it open: after closing, the calls do nothing.
pub struct Host<S: Surface> {
    view: Weak<SurfaceView>,
    open: rc::Weak<Open<S>>,
}

impl<S: Surface> Clone for Host<S> {
    fn clone(&self) -> Self {
        Self {
            view: self.view.clone(),
            open: self.open.clone(),
        }
    }
}

impl<S: Surface + 'static> Host<S> {
    /// Shows `surface`; `frame` is in screen points, without the title bar. `closed` follows both
    /// `Effect::Close` and the close button.
    pub fn open(
        mtm: MainThreadMarker,
        kind: Kind,
        frame: NSRect,
        surface: S,
        command: impl Fn(&Self, S::Command) + 'static,
        closed: impl Fn() + 'static,
    ) -> Self {
        let open = Rc::new(Open {
            surface: RefCell::new(surface),
            command: Box::new(command),
            closed: Box::new(closed),
        });
        let view = SurfaceView::new(mtm, open.clone());
        let host = Self {
            view: Weak::from_retained(&view),
            open: Rc::downgrade(&open),
        };
        view.show(&kind, frame);
        host
    }

    /// Input of this surface only: `change` calls a method of it and returns its effects.
    pub fn update(&self, change: impl FnOnce(&mut S) -> Vec<Effect<S::Command>>) {
        if let (Some(view), Some(open)) = (self.view.load(), self.open.upgrade()) {
            view.settle(|| {
                let effects = change(&mut open.surface.borrow_mut());
                open.perform(&view, effects);
            });
        }
    }

    /// `moved` follows every new place or size of the window.
    pub fn on_move(&self, moved: impl Fn() + 'static) {
        if let Some(view) = self.view.load() {
            view.ivars().moved.replace(Some(Rc::new(moved)));
        }
    }

    pub fn window(&self) -> Option<Retained<NSWindow>> {
        self.view.load()?.window()
    }
}

impl<S: Surface + 'static> Window<S> for Host<S> {
    fn update(&self, change: impl FnOnce(&mut S) -> Vec<Effect<S::Command>>) {
        self.update(change);
    }

    fn show(&self) {
        if let Some(window) = self.window() {
            set_shown(&window, true);
            if window.isMiniaturized() {
                window.deminiaturize(None);
            }
            give_keyboard(&window);
        }
    }

    fn bring_back(&self) {
        if let Some(window) = self.window() {
            set_shown(&window, true);
            if window.isVisible() || window.isMiniaturized() {
                return;
            }
            if is_active() {
                give_keyboard(&window);
            } else {
                front::opened(window.mtm());
                window.orderFront(None);
            }
        }
    }

    /// A window that is only invisible keeps the drag that started in it.
    fn hide(&self) {
        if let Some(window) = self.window() {
            set_shown(&window, false);
        }
        if let Some(view) = self.view.load() {
            view.rest();
        }
    }

    fn leave(&self) {
        if let Some(window) = self.window() {
            window.orderOut(None);
            front::left(&window);
        }
        if let Some(view) = self.view.load() {
            view.rest();
        }
    }

    fn close(&self) {
        self.update(|_| vec![Effect::Close]);
    }

    fn is_open(&self) -> bool {
        self.window().is_some()
    }
}

fn set_shown(window: &NSWindow, shown: bool) {
    let set = |window: &NSWindow| {
        window.setAlphaValue(if shown { 1.0 } else { 0.0 });
        window.setIgnoresMouseEvents(!shown);
    };
    set(window);
    for tab in window.childWindows().iter().flatten() {
        set(&tab);
    }
}

type OnCommand<S> = Box<dyn Fn(&Host<S>, <S as Surface>::Command)>;

struct Open<S: Surface> {
    surface: RefCell<S>,
    command: OnCommand<S>,
    closed: Box<dyn Fn()>,
}

impl<S: Surface + 'static> Open<S> {
    // The surface is not borrowed here: AppKit and commands call back into it.
    fn perform(self: &Rc<Self>, view: &SurfaceView, effects: Vec<Effect<S::Command>>) {
        for effect in effects {
            match effect {
                Effect::Command(command) => {
                    let host = Host {
                        view: Weak::new(view),
                        open: Rc::downgrade(self),
                    };
                    (self.command)(&host, command);
                }
                Effect::Redraw(rect) => view.redraw(rect),
                Effect::Close => view.close(),
                Effect::Cursor(cursor) => view.set_cursor(cursor),
                Effect::EditText(field) => view.edit_text(field.as_ref()),
                Effect::Menu(menu) => {
                    view.ivars().menu.replace(Some(menu));
                }
                Effect::WakeAfter(delay) => view.wake_after(delay.as_secs_f64()),
                Effect::Animate => view.animate(),
                Effect::Copy(clip) => {
                    let pasteboard = NSPasteboard::generalPasteboard();
                    let copied = write_items(&pasteboard, items(&clip));
                    if copied.is_none() {
                        return view.dispatch(Event::CopyFailed);
                    }
                }
                Effect::StartDrag(files) => view.start_drag(&files),
                Effect::MoveWindow => view.ivars().moves.set(true),
            }
        }
    }
}

/// `Open` without its type: an Objective-C class cannot be generic.
trait Client {
    fn paint(&self, canvas: &mut CgCanvas);
    fn plates(&self) -> Option<Plates>;
    fn paint_over(&self, canvas: &mut CgCanvas);
    fn event(self: Rc<Self>, view: &SurfaceView, event: &Event);
    fn close(self: Rc<Self>, view: &SurfaceView);
    fn closed(&self);
}

impl<S: Surface + 'static> Client for Open<S> {
    fn paint(&self, canvas: &mut CgCanvas) {
        self.surface.borrow_mut().paint(canvas);
    }

    fn plates(&self) -> Option<Plates> {
        self.surface.borrow().plates()
    }

    fn paint_over(&self, canvas: &mut CgCanvas) {
        self.surface.borrow_mut().paint_over(canvas);
    }

    fn event(self: Rc<Self>, view: &SurfaceView, event: &Event) {
        let effects = self.surface.borrow_mut().event(event, &CoreText);
        self.perform(view, effects);
    }

    fn close(self: Rc<Self>, view: &SurfaceView) {
        let effects = self.surface.borrow_mut().close(&CoreText);
        self.perform(view, effects);
    }

    fn closed(&self) {
        (self.closed)();
    }
}

pub struct Ivars {
    client: RefCell<Option<Rc<dyn Client>>>,
    /// Keeps the window, which keeps this view, until it closes.
    window: RefCell<Option<Retained<NSWindow>>>,
    key_up_monitor: RefCell<Option<Retained<AnyObject>>>,
    view: Cell<Option<View>>,
    modifiers: Cell<Modifiers>,
    /// When the window got the keyboard, on the clock of the events.
    key_since: Cell<f64>,
    down: RefCell<Vec<u16>>,
    /// Buttons whose `PointerUp` is due.
    primary: Cell<bool>,
    secondary: Cell<bool>,
    /// The last press or move of the primary button while it is down: a drag starts from it.
    held: RefCell<Option<Retained<NSEvent>>>,
    cursor: RefCell<Retained<NSCursor>>,
    field: RefCell<Option<Field>>,
    menu: RefCell<Option<Menu>>,
    moves: Cell<bool>,
    picked: Cell<Option<usize>>,
    picture: RefCell<Option<Picture>>,
    /// Instead of a painted layer, while the surface has plates.
    scene: RefCell<Option<Scene>>,
    moved: RefCell<Option<Rc<dyn Fn()>>>,
    events: RefCell<VecDeque<Event>>,
    settling: Cell<bool>,
    /// Runs only while something moves; with the time of its last picture.
    clock: RefCell<Option<(Retained<CADisplayLink>, f64)>>,
    /// The surface waits for a picture.
    animates: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShotPanel"]
    #[ivars = bool]
    struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            *self.ivars()
        }
    }
);

define_class!(
    /// Image data of a dragged file, made only when the receiver asks for it.
    #[unsafe(super(NSObject))]
    #[name = "ShotDraggedImage"]
    #[ivars = PathBuf]
    struct DraggedImage;

    unsafe impl NSObjectProtocol for DraggedImage {}

    unsafe impl NSPasteboardItemDataProvider for DraggedImage {
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(&self, _: Option<&NSPasteboard>, item: &NSPasteboardItem, kind: &NSString) {
            if let Ok(png) = std::fs::read(self.ivars()) {
                let png = NSData::with_bytes(&png);
                let data = if kind == unsafe { NSPasteboardTypePNG } {
                    Some(png)
                } else {
                    clipboard_tiff(&png)
                };
                if let Some(data) = data {
                    item.setData_forType(&data, kind);
                }
            }
        }
    }
);

define_class!(
    #[unsafe(super(CALayer))]
    #[name = "ShotLayer"]
    struct Layer;

    impl Layer {
        #[unsafe(method(display))]
        fn display(&self) {
            let view = self.delegate().and_then(|view| {
                let view: Retained<AnyObject> = view.into();
                view.downcast::<SurfaceView>().ok()
            });
            if !view.is_some_and(|view| view.show_plates(self)) {
                let _: () = unsafe { msg_send![super(self), display] };
            }
        }
    }
);

impl Layer {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShotSurfaceView"]
    #[ivars = Ivars]
    pub struct SurfaceView;

    unsafe impl NSObjectProtocol for SurfaceView {}

    impl SurfaceView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            // A click beside the open field leaves it the keyboard until the surface closes it.
            self.ivars().field.borrow().is_none()
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            let acts = NSWindowStyleMask::NonactivatingPanel | NSWindowStyleMask::FullSizeContentView;
            self.window().is_some_and(|window| window.styleMask().intersects(acts))
        }

        /// The layer of AppKit soon paints on the GPU, whose buffers take 230 MB for any window.
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            Layer::new().into_super()
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let client = self.ivars().client.borrow().clone();
            if let (Some(client), Some(context)) = (client, NSGraphicsContext::currentContext()) {
                let context = context.CGContext();
                let scale = 1.0 / self.scale();
                CGContext::save_g_state(Some(&context));
                CGContext::scale_ctm(Some(&context), scale, scale);
                client.paint(&mut CgCanvas::keeping(&context, &self.ivars().picture));
                CGContext::restore_g_state(Some(&context));
            }
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.report_view();
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            self.report_view();
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn appearance_changed(&self) {
            self.report_view();
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.pointer_moved(event);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.pointer_moved(event);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            if self.ivars().primary.get() {
                self.ivars().held.replace(Some(event.retain()));
            }
            self.pointer_moved(event);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.pointer_moved(event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            NSCursor::arrowCursor().set();
            self.dispatch(Event::PointerLeave);
        }

        /// Else AppKit keeps the presses on the title row, to move the window itself.
        #[unsafe(method(mouseDownCanMoveWindow))]
        fn moves_window(&self) -> bool {
            false
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.pressed(event, Button::Primary);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.pressed(event, Button::Secondary);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.released(
                self.point(event.locationInWindow()),
                Button::Primary,
                keys::modifiers(event),
            );
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.released(
                self.point(event.locationInWindow()),
                Button::Secondary,
                keys::modifiers(event),
            );
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            const LINE: f64 = 16.0;
            let unit = self.scale() * if event.hasPreciseScrollingDeltas() { 1.0 } else { LINE };
            let delta = Point::new(event.scrollingDeltaX() * unit, event.scrollingDeltaY() * unit);
            // Fingers have phases, on a Magic Mouse too.
            let fingers = !(event.phase() | event.momentumPhase()).is_empty();
            // What scrolls a page up zooms in. `isDirectionInvertedFromDevice` must not count:
            // programs that turn the wheel round change the delta and leave the flag.
            let notches = (!fingers && delta.y != 0.0).then(|| {
                // The system makes notches in a row longer; a smoothed wheel sends parts.
                if event.hasPreciseScrollingDeltas() {
                    (event.scrollingDeltaY() / LINE).clamp(-1.0, 1.0)
                } else {
                    delta.y.signum()
                }
            });
            if delta != Point::default() {
                self.dispatch(Event::Scroll {
                    at: self.point(event.locationInWindow()),
                    delta,
                    modifiers: keys::modifiers(event),
                    notches,
                });
            }
        }

        #[unsafe(method(magnifyWithEvent:))]
        fn magnify(&self, event: &NSEvent) {
            self.dispatch(Event::Pinch {
                at: self.point(event.locationInWindow()),
                factor: (1.0 + event.magnification()).max(0.1),
            });
        }

        #[unsafe(method(keyDown:))]
        fn on_key_down(&self, event: &NSEvent) {
            self.key_down(event);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
            let window = self.window();
            let window = window.filter(|open| open.styleMask().contains(NSWindowStyleMask::Closable));
            if self.is_stale(event) {
                return Bool::YES;
            }
            let command = Modifiers { meta: true, ..Modifiers::default() };
            if let Some(window) = window
                && keys::key(event) == Some(Key::KeyW)
                && keys::modifiers(event) == command
            {
                // A held key would close the next window too.
                if !event.isARepeat() {
                    window.performClose(None);
                }
                return Bool::YES;
            }
            // The surface comes before the Edit menu. A selection on the live screen has no menu,
            // but AppKit would look there: `⌘Q` over it would quit.
            let editing = matches!(
                keys::key(event),
                Some(Key::KeyA | Key::KeyC | Key::KeyV | Key::KeyX | Key::KeyZ)
            );
            let panel = self.window().is_some_and(|window| {
                window.styleMask().contains(NSWindowStyleMask::NonactivatingPanel)
            });
            let ours = self.ivars().field.borrow().is_none() && (editing || panel);
            if ours && keys::modifiers(event).meta {
                self.key_down(event);
                return Bool::YES;
            }
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(keyUp:))]
        fn on_key_up(&self, event: &NSEvent) {
            self.key_up(event);
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let modifiers = keys::modifiers(event);
            self.ivars().modifiers.set(modifiers);
            self.dispatch(Event::Modifiers(modifiers));
        }

        #[unsafe(method(wake))]
        fn wake(&self) {
            self.dispatch(Event::Wake);
        }

        #[unsafe(method(frame:))]
        fn on_frame(&self, link: &CADisplayLink) {
            let now = link.targetTimestamp();
            let last = match self.ivars().clock.borrow_mut().as_mut() {
                Some((_, last)) => std::mem::replace(last, now),
                None => return,
            };
            self.ivars().animates.set(false);
            // A late picture does not skip the movement.
            let passed = (now - last).clamp(0.0, 0.05);
            self.dispatch(Event::Frame(Duration::from_secs_f64(passed)));
            if !self.ivars().animates.get() {
                self.stop_clock();
            }
        }

        #[unsafe(method(undo:))]
        fn undo(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::Perform("edit.undo"));
        }

        #[unsafe(method(redo:))]
        fn redo(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::Perform("edit.redo"));
        }

        #[unsafe(method(copy:))]
        fn copy(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::Perform("edit.copy"));
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, _: &NSMenuItem) -> bool {
            self.window().is_some_and(|window| front::is_of_capture(&window))
        }

        #[unsafe(method(pick:))]
        fn pick(&self, item: &NSMenuItem) {
            self.ivars().picked.set(usize::try_from(item.tag()).ok());
        }
    }

    unsafe impl NSWindowDelegate for SurfaceView {
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _: &NSNotification) {
            let now = NSProcessInfo::processInfo().systemUptime();
            self.ivars().key_since.set(now);
            if let Some(window) = self.window() {
                front::took_keyboard(&window);
            }
            self.dispatch(Event::Focus(true));
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _: &NSNotification) {
            self.ivars().modifiers.take();
            self.ivars().down.take();
            self.dispatch(Event::Focus(false));
        }

        #[unsafe(method(windowDidMove:))]
        fn window_did_move(&self, _: &NSNotification) {
            self.moved();
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _: &NSNotification) {
            self.moved();
        }

        #[unsafe(method(windowWillUseStandardFrame:defaultFrame:))]
        fn zoomed_frame(&self, window: &NSWindow, mut frame: NSRect) -> NSRect {
            if window.childWindows().is_some_and(|tabs| !tabs.is_empty()) {
                frame.size.width -= ear::SIZE.width;
            }
            frame
        }

        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _: &NSWindow) -> bool {
            self.dispatch(Event::Focus(false));
            let client = self.ivars().client.borrow().clone();
            if let Some(client) = client {
                self.settle(|| client.close(self));
            }
            false
        }
    }

    unsafe impl NSDraggingSource for SurfaceView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn drag_operations(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn drag_ended(&self, _: &NSDraggingSession, _: NSPoint, operation: NSDragOperation) {
            self.release_lost();
            self.dispatch(Event::DragEnd {
                dropped: operation != NSDragOperation::None,
            });
        }
    }
);

impl SurfaceView {
    fn new(mtm: MainThreadMarker, client: Rc<dyn Client>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            client: RefCell::new(Some(client)),
            window: RefCell::default(),
            key_up_monitor: RefCell::default(),
            view: Cell::default(),
            modifiers: Cell::default(),
            key_since: Cell::default(),
            down: RefCell::default(),
            primary: Cell::default(),
            secondary: Cell::default(),
            held: RefCell::default(),
            cursor: RefCell::new(NSCursor::arrowCursor()),
            field: RefCell::default(),
            menu: RefCell::default(),
            moves: Cell::default(),
            picked: Cell::default(),
            picture: RefCell::default(),
            scene: RefCell::default(),
            moved: RefCell::default(),
            events: RefCell::default(),
            settling: Cell::default(),
            clock: RefCell::default(),
            animates: Cell::default(),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this.setWantsLayer(true);
        this.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::DuringViewResize);
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&this),
                None,
            )
        };
        this.addTrackingArea(&area);
        this
    }

    /// `false`: the surface has none and is painted.
    fn show_plates(&self, on: &CALayer) -> bool {
        let client = self.ivars().client.borrow().clone();
        let mut scene = self.ivars().scene.borrow_mut();
        let Some((client, plates)) = client.and_then(|client| {
            let plates = client.plates()?;
            Some((client, plates))
        }) else {
            scene.take();
            return false;
        };
        let scene = scene.get_or_insert_default();
        scene.show(on, self.scale(), &plates, |canvas| {
            client.paint_over(canvas)
        });
        true
    }

    fn show(&self, kind: &Kind, frame: NSRect) {
        let mtm = self.mtm();
        let window: Retained<NSWindow> = match kind {
            Kind::Overlay(window) => window.clone(),
            Kind::Panel | Kind::Tab(_) => panel(mtm, false, frame),
            Kind::Window { .. } | Kind::Capture { .. } => {
                let style = NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable;
                let buffered = NSBackingStoreType::Buffered;
                let window = OrdinaryWindow::alloc(mtm).set_ivars(front::Ivars::default());
                let window: Retained<OrdinaryWindow> = unsafe {
                    msg_send![super(window), initWithContentRect: frame, styleMask: style,
                        backing: buffered, defer: false]
                };
                window.into_super()
            }
        };
        unsafe { window.setReleasedWhenClosed(false) };
        // As the captures: no conversion of every image, and 4 bytes per pixel on wide displays.
        window.setColorSpace(Some(&NSColorSpace::sRGBColorSpace()));
        window.setDepthLimit(NSWindowDepth::TwentyfourBitRGB);
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        self.ivars().window.replace(Some(window.clone()));
        if let Kind::Capture { .. } = kind {
            window.setStyleMask(window.styleMask() | NSWindowStyleMask::FullSizeContentView);
            window.setTitlebarAppearsTransparent(true);
            window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
            window.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);
            window.setAnimationBehavior(NSWindowAnimationBehavior::None);
            // The tab would be outside the screen.
            window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenNone);
            window.setFrame_display(frame, false);
        }
        // The first `View` waits for the end: its answer may be `Close`.
        self.settle(|| {
            window.setContentView(Some(self));
            window.makeFirstResponder(Some(self));
            self.report_view();
            self.watch_key_up();
        });
        if self.ivars().window.borrow().is_none() {
            return;
        }

        match kind {
            Kind::Overlay(_) => {
                window.setLevel(NSScreenSaverWindowLevel);
                window.setHasShadow(false);
                window.makeKeyAndOrderFront(None);
            }
            Kind::Panel => {
                window.setLevel(NSStatusWindowLevel);
                window.orderFrontRegardless();
            }
            Kind::Tab(owner) => {
                window.setCollectionBehavior(NSWindowCollectionBehavior::IgnoresCycle);
                unsafe { owner.addChildWindow_ordered(&window, NSWindowOrderingMode::Below) };
            }
            Kind::Window { title } | Kind::Capture { title } => {
                window.setTitle(&NSString::from_str(title));
                give_keyboard(&window);
            }
        }
    }

    /// AppKit drops the release of a key while `⌘` is held.
    fn watch_key_up(&self) {
        let view = Weak::new(self);
        let monitor = RcBlock::new(move |event: NonNull<NSEvent>| {
            let released = unsafe { event.as_ref() };
            if released
                .modifierFlags()
                .contains(NSEventModifierFlags::Command)
                && let Some(view) = view.load()
                && released.windowNumber()
                    == view.window().map_or(0, |window| window.windowNumber())
            {
                view.key_up(released);
                return null_mut();
            }
            event.as_ptr()
        });
        let monitor = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyUp, &monitor)
        };
        self.ivars().key_up_monitor.replace(monitor);
    }

    /// Runs `first`, then every event it caused, one after another; a menu opens at the very end,
    /// because it runs its own event loop.
    fn settle(&self, first: impl FnOnce()) {
        let ivars = self.ivars();
        if ivars.settling.replace(true) {
            return first();
        }
        first();
        loop {
            let event = ivars.events.borrow_mut().pop_front();
            let client = ivars.client.borrow().clone();
            let (Some(event), Some(client)) = (event, client) else {
                break;
            };
            client.event(self, &event);
        }
        ivars.settling.set(false);
        if let Some(menu) = ivars.menu.take() {
            self.pop_up(&menu);
        }
        // It draws while it lasts, so the surface has to get every new size at once.
        if ivars.moves.take() {
            self.move_window();
        }
    }

    fn moved(&self) {
        let moved = self.ivars().moved.borrow().clone();
        if let Some(moved) = moved {
            moved();
        }
    }

    fn dispatch(&self, event: Event) {
        self.settle(|| self.ivars().events.borrow_mut().push_back(event));
    }

    fn close(&self) {
        let ivars = self.ivars();
        let Some(window) = ivars.window.take() else {
            return;
        };
        self.edit_text(None);
        let client = ivars.client.take();
        ivars.moved.take();
        self.cancel_wake();
        self.stop_clock();
        if let Some(monitor) = ivars.key_up_monitor.take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        window.setDelegate(None);
        if let Some(owner) = window.parentWindow() {
            owner.removeChildWindow(&window);
        }
        window.close();
        ivars.scene.take();
        ivars.picture.take();
        front::left(&window);
        // This may run inside an event of the window: it has to outlive the event.
        let _ = Retained::autorelease_ptr(window);
        if let Some(client) = client {
            client.closed();
        }
    }

    fn scale(&self) -> f64 {
        self.window()
            .map_or(1.0, |window| window.backingScaleFactor())
    }

    fn report_view(&self) {
        if self.window().is_none() {
            return;
        }
        let scale = self.scale();
        // AppKit does it only for its own layers.
        if let Some(layer) = self.layer() {
            layer.setContentsScale(scale);
        }
        let size = self.bounds().size;
        let names =
            unsafe { NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]) };
        let name = self
            .effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&names);
        let view = View {
            size: Size {
                width: (size.width * scale).round(),
                height: (size.height * scale).round(),
            },
            scale,
            dark: name.is_some_and(|name| &*name == unsafe { NSAppearanceNameDarkAqua }),
        };
        if self.ivars().view.replace(Some(view)) != Some(view) {
            self.setNeedsDisplay(true);
            self.dispatch(Event::View(view));
        }
    }

    /// Physical pixels of the surface from a point of the window.
    fn point(&self, in_window: NSPoint) -> Point {
        let at = self.convertPoint_fromView(in_window, None);
        let scale = self.scale();
        Point::new(at.x * scale, at.y * scale)
    }

    fn pointer_moved(&self, event: &NSEvent) {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        let over_field = |field: &Field| field.contains(at);
        if !self.ivars().field.borrow().as_ref().is_some_and(over_field) {
            // AppKit resets it whenever the pointer crosses into another area.
            self.ivars().cursor.borrow().set();
        }
        // Of a window that opens under the pointer the event says that no key is down.
        let entered = event.r#type() == NSEventType::MouseEntered;
        let modifiers = if entered {
            keys::held()
        } else {
            keys::modifiers(event)
        };
        self.dispatch(Event::PointerMove {
            at: self.point(event.locationInWindow()),
            modifiers,
        });
    }

    fn due(&self, button: Button) -> &Cell<bool> {
        match button {
            Button::Primary => &self.ivars().primary,
            Button::Secondary => &self.ivars().secondary,
        }
    }

    fn pressed(&self, event: &NSEvent, button: Button) {
        self.take_keyboard();
        self.due(button).set(true);
        if button == Button::Primary {
            self.ivars().held.replace(Some(event.retain()));
        }
        self.dispatch(Event::PointerDown {
            at: self.point(event.locationInWindow()),
            button,
            clicks: u32::try_from(event.clickCount()).unwrap_or(1),
            modifiers: keys::modifiers(event),
        });
    }

    /// Of a window of the capture that is behind another application.
    fn take_keyboard(&self) {
        let window = self.window().filter(|window| {
            let mask = window.styleMask();
            mask.contains(NSWindowStyleMask::FullSizeContentView)
                && !(window.isKeyWindow() && is_active())
        });
        if let Some(window) = window {
            give_keyboard(&window);
        }
    }

    fn released(&self, at: Point, button: Button, modifiers: Modifiers) {
        if button == Button::Primary {
            self.ivars().held.take();
        }
        if self.due(button).replace(false) {
            self.dispatch(Event::PointerUp {
                at,
                button,
                modifiers,
            });
        }
    }

    /// Menus and drags take the release of the button that started them.
    fn release_lost(&self) {
        if let Some(window) = self.window() {
            let at = self.point(window.mouseLocationOutsideOfEventStream());
            for button in [Button::Primary, Button::Secondary] {
                self.released(at, button, self.ivars().modifiers.get());
            }
        }
    }

    /// Pressed before the window had the keyboard, for something else: still in the queue, or held
    /// and repeating.
    fn is_stale(&self, event: &NSEvent) -> bool {
        let (key, at) = (event.keyCode(), event.timestamp());
        let mut down = self.ivars().down.borrow_mut();
        if event.isARepeat() {
            return !down.contains(&key);
        }
        let stale = at > 0.0 && at < self.ivars().key_since.get();
        if !stale && !down.contains(&key) {
            down.push(key);
        }
        stale
    }

    fn key_down(&self, event: &NSEvent) {
        if self.is_stale(event) {
            return;
        }
        if let Some(key) = keys::key(event) {
            self.dispatch(Event::KeyDown {
                key,
                repeat: event.isARepeat(),
                modifiers: keys::modifiers(event),
                sign: keys::sign(event),
            });
        }
    }

    fn key_up(&self, event: &NSEvent) {
        self.ivars()
            .down
            .borrow_mut()
            .retain(|key| *key != event.keyCode());
        if let Some(key) = keys::key(event) {
            self.dispatch(Event::KeyUp {
                key,
                modifiers: keys::modifiers(event),
            });
        }
    }

    fn redraw(&self, rect: Rect) {
        let (left, top) = (rect.x.floor(), rect.y.floor());
        let (right, bottom) = (rect.right().ceil(), rect.bottom().ceil());
        let whole = Rect::new(left, top, right - left, bottom - top);
        self.setNeedsDisplayInRect(to_points(whole, self.scale()));
    }

    fn set_cursor(&self, cursor: Cursor) {
        let resize = |position, directions| {
            NSCursor::frameResizeCursorFromPosition_inDirections(position, directions)
        };
        let all = NSCursorFrameResizeDirections::All;
        let cursor = match cursor {
            Cursor::Arrow => NSCursor::arrowCursor(),
            Cursor::Crosshair => NSCursor::crosshairCursor(),
            Cursor::Move => NSCursor::openHandCursor(),
            Cursor::Moving => NSCursor::closedHandCursor(),
            Cursor::ResizeHorizontal => resize(NSCursorFrameResizePosition::Left, all),
            Cursor::ResizeVertical => resize(NSCursorFrameResizePosition::Top, all),
            Cursor::ResizeFalling => resize(NSCursorFrameResizePosition::TopLeft, all),
            Cursor::ResizeRising => resize(NSCursorFrameResizePosition::TopRight, all),
        };
        cursor.set();
        self.ivars().cursor.replace(cursor);
    }

    fn edit_text(&self, field: Option<&papershot_core::surface::TextField>) {
        let open = &self.ivars().field;
        if let Some(field) = field
            && let Some(open) = open.borrow().as_ref()
            && open.restyle(self.scale(), field)
        {
            return;
        }
        if let Some(old) = open.take() {
            old.close();
        }
        match field {
            Some(field) => {
                let new = Field::open(self.mtm(), self, field);
                open.replace(Some(new));
            }
            None => {
                if let Some(window) = self.window() {
                    window.makeFirstResponder(Some(self));
                }
            }
        }
    }

    fn animate(&self) {
        let seen = |window: Retained<NSWindow>| window.isVisible() && window.alphaValue() > 0.0;
        if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
            || !self.window().is_some_and(seen)
        {
            return self.dispatch(Event::Frame(Duration::MAX));
        }
        self.ivars().animates.set(true);
        let mut clock = self.ivars().clock.borrow_mut();
        if clock.is_none() {
            let link = unsafe { self.displayLinkWithTarget_selector(self, sel!(frame:)) };
            // Common modes: also while a menu or a drag tracks the pointer.
            unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
            *clock = Some((link, f64::INFINITY));
        }
    }

    /// Nobody sees the rest of a movement.
    fn rest(&self) {
        if self.ivars().clock.borrow().is_some() {
            self.stop_clock();
            self.dispatch(Event::Frame(Duration::MAX));
        }
    }

    /// The clock keeps this view.
    fn stop_clock(&self) {
        if let Some((link, _)) = self.ivars().clock.take() {
            link.invalidate();
        }
    }

    fn cancel_wake(&self) {
        unsafe {
            NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(
                self,
                sel!(wake),
                None,
            );
        }
    }

    fn wake_after(&self, seconds: f64) {
        self.cancel_wake();
        // Common modes: also while a menu or a drag tracks the pointer.
        unsafe {
            let modes = NSArray::from_slice(&[NSRunLoopCommonModes]);
            self.performSelector_withObject_afterDelay_inModes(sel!(wake), None, seconds, &modes);
        }
    }

    fn pop_up(&self, menu: &Menu) {
        let native = NSMenu::new(self.mtm());
        native.setAutoenablesItems(false);
        for (index, title) in menu.items.iter().enumerate() {
            if menu.lines.contains(&index) {
                native.addItem(&NSMenuItem::separatorItem(self.mtm()));
            }
            let item = unsafe {
                native.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(&title.replace('\t', "    ")),
                    Some(sel!(pick:)),
                    ns_string!(""),
                )
            };
            unsafe { item.setTarget(Some(self)) };
            item.setTag(index as isize);
            item.setState(isize::from(menu.checked == Some(index)));
        }
        self.ivars().picked.set(None);
        let scale = self.scale();
        let at = NSPoint::new(menu.at.x / scale, menu.at.y / scale);
        crate::app::without_escape(|| {
            native.popUpMenuPositioningItem_atLocation_inView(None, at, Some(self));
        });
        self.release_lost();
        self.dispatch(Event::Menu(self.ivars().picked.take()));
    }

    fn move_window(&self) {
        let event = self.ivars().held.borrow().clone();
        let Some((window, event)) = self.window().zip(event) else {
            return;
        };
        if event.clickCount() == 2 {
            let key = ns_string!("AppleActionOnDoubleClick");
            let action = NSUserDefaults::standardUserDefaults().stringForKey(key);
            match action.map(|action| action.to_string()).as_deref() {
                Some("None") => {}
                Some("Minimize") => window.performMiniaturize(None),
                _ => window.performZoom(None),
            }
        } else {
            window.performWindowDragWithEvent(&event);
        }
        // The system keeps the release.
        self.release_lost();
    }

    fn start_drag(&self, files: &[PathBuf]) {
        let event = self.ivars().held.borrow().clone();
        let Some(event) = event else {
            return self.dispatch(Event::DragEnd { dropped: false });
        };
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        let side = 64.0;
        let origin = NSPoint::new(at.x - side / 2.0, at.y - side / 2.0);
        let items: Vec<_> = files
            .iter()
            .map(|file| {
                let content = file_item(file);
                if is_png(file) {
                    let image = DraggedImage::alloc().set_ivars(file.clone());
                    let image: Retained<DraggedImage> = unsafe { msg_send![super(image), init] };
                    let kinds = unsafe {
                        NSArray::from_slice(&[NSPasteboardTypePNG, NSPasteboardTypeTIFF])
                    };
                    content.setDataProvider_forTypes(ProtocolObject::from_ref(&*image), &kinds);
                }
                let item = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(&*content),
                );
                let path = NSString::from_str(&file.to_string_lossy());
                let icon = NSWorkspace::sharedWorkspace().iconForFile(&path);
                let frame = NSRect::new(origin, NSSize::new(side, side));
                unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
                item
            })
            .collect();
        self.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&items),
            &event,
            ProtocolObject::from_ref(self),
        );
    }
}

pub fn overlay_window(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSWindow> {
    panel(mtm, true, frame)
}

fn panel(mtm: MainThreadMarker, takes_keys: bool, frame: NSRect) -> Retained<NSWindow> {
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let buffered = NSBackingStoreType::Buffered;
    let panel = Panel::alloc(mtm).set_ivars(takes_keys);
    let panel: Retained<Panel> = unsafe {
        msg_send![super(panel), initWithContentRect: frame, styleMask: style,
            backing: buffered, defer: false]
    };
    panel.setHidesOnDeactivate(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.into_super().into_super()
}

fn to_points(rect: Rect, scale: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x / scale, rect.y / scale),
        NSSize::new(rect.width / scale, rect.height / scale),
    )
}

fn is_png(file: &Path) -> bool {
    file.extension().is_some_and(|extension| extension == "png")
}

fn file_item(file: &Path) -> Retained<NSPasteboardItem> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
    let url = url.absoluteString().expect("a file URL is absolute");
    let item = NSPasteboardItem::new();
    item.setString_forType(&url, unsafe { NSPasteboardTypeFileURL });
    item
}

pub const REFUSED: &str = "Could not write to the clipboard.";

/// The clipboard, emptied for something still being made: until then nothing older can be pasted
/// in its place.
pub struct Claim {
    pasteboard: String,
    pub change: isize,
}

impl Claim {
    pub fn new() -> Self {
        Self::on(&NSPasteboard::generalPasteboard())
    }

    pub fn on(pasteboard: &NSPasteboard) -> Self {
        Self {
            pasteboard: pasteboard.name().to_string(),
            change: pasteboard.clearContents(),
        }
    }

    /// For something that takes long: the old content stays until then.
    pub fn later() -> Self {
        let pasteboard = NSPasteboard::generalPasteboard();
        Self::at(&pasteboard, pasteboard.changeCount())
    }

    /// For what is there at `change`.
    pub fn at(pasteboard: &NSPasteboard, change: isize) -> Self {
        Self {
            pasteboard: pasteboard.name().to_string(),
            change,
        }
    }

    /// One image in both formats. `Some` identifies the pasteboard ownership of this write.
    pub fn image_change(self, png: &NSData, tiff: &NSData) -> Result<Option<isize>, ()> {
        self.write_change(|pasteboard| write_image(pasteboard, png, tiff))
    }

    pub fn files_change(self, files: &[PathBuf]) -> Result<Option<isize>, ()> {
        let items = files.iter().map(|file| file_item(file)).collect();
        self.write_change(|pasteboard| write_items(pasteboard, items).map(Some).ok_or(()))
    }

    fn write_change(
        self,
        write: impl FnOnce(&NSPasteboard) -> Result<Option<isize>, ()>,
    ) -> Result<Option<isize>, ()> {
        let name = NSString::from_str(&self.pasteboard);
        let pasteboard = NSPasteboard::pasteboardWithName(&name);
        if pasteboard.changeCount() != self.change {
            return Ok(None);
        }
        write(&pasteboard)
    }
}

/// Puts `clip` where `change` was; `None`: something newer is there.
pub fn replace(
    pasteboard: &NSPasteboard,
    change: isize,
    clip: &Clip,
) -> Result<Option<isize>, String> {
    let claim = Claim::at(pasteboard, change);
    let written =
        claim.write_change(|pasteboard| write_items(pasteboard, items(clip)).map(Some).ok_or(()));
    written.map_err(|()| REFUSED.into())
}

/// Empties the clipboard if it is still at `change`, and gives the count after it.
pub fn clear(pasteboard: &NSPasteboard, change: isize) -> Option<isize> {
    (pasteboard.changeCount() == change).then(|| pasteboard.clearContents())
}

/// By the C interface: `NSPasteboard` keeps what was written through it in this process until the
/// next copy, and the bitmap of a screen has 30 MB. As `Claim::image_change`.
fn write_image(
    pasteboard: &NSPasteboard,
    png: &NSData,
    tiff: &NSData,
) -> Result<Option<isize>, ()> {
    const CLIENT_IS_OWNER: u32 = 1 << 1;
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C-unwind" {
        fn PasteboardCreate(name: &NSString, made: *mut Option<NonNull<CFType>>) -> i32;
        fn PasteboardClear(pasteboard: &CFType) -> i32;
        fn PasteboardSynchronize(pasteboard: &CFType) -> u32;
        fn PasteboardPutItemFlavor(
            pasteboard: &CFType,
            item: usize,
            kind: &NSString,
            data: &NSData,
            flags: u32,
        ) -> i32;
    }
    unsafe {
        let mut made = None;
        PasteboardCreate(&pasteboard.name(), &mut made);
        let own = CFRetained::from_raw(made.ok_or(())?);
        if PasteboardClear(&own) != 0 {
            return Err(());
        }
        let put = |kind, data| PasteboardPutItemFlavor(&own, 1, kind, data, 0) == 0;
        let written = put(NSPasteboardTypePNG, png) && put(NSPasteboardTypeTIFF, tiff);
        // Right after the clearing it is still the old one.
        let change = pasteboard.changeCount();
        if PasteboardSynchronize(&own) & CLIENT_IS_OWNER == 0 {
            return Ok(None);
        }
        written.then_some(Some(change)).ok_or(())
    }
}

fn items(clip: &Clip) -> Vec<Retained<NSPasteboardItem>> {
    match clip {
        Clip::Text(text) => {
            let item = NSPasteboardItem::new();
            item.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
            vec![item]
        }
        Clip::Files(files) => files.iter().map(|file| file_item(file)).collect(),
    }
}

/// The count after it; `None`: nothing was copied.
fn write_items(pasteboard: &NSPasteboard, items: Vec<Retained<NSPasteboardItem>>) -> Option<isize> {
    let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    let change = pasteboard.clearContents();
    pasteboard
        .writeObjects(&NSArray::from_retained_slice(&items))
        .then_some(change)
}

/// A pasteboard of one test, not the clipboard of the user.
#[cfg(test)]
pub struct OwnPasteboard(
    Retained<NSPasteboard>,
    #[expect(dead_code)] std::sync::MutexGuard<'static, u32>,
);

#[cfg(test)]
impl OwnPasteboard {
    /// One at a time: AppKit crashes when threads fill its table of types together. Its own unique
    /// names repeat when two are made at the same moment, in another process too.
    pub fn new() -> Self {
        static TURN: std::sync::Mutex<u32> = std::sync::Mutex::new(0);
        let mut turn = TURN.lock().unwrap_or_else(|failed| failed.into_inner());
        *turn += 1;
        let name = format!("shot-{}-{turn}", std::process::id());
        let pasteboard = NSPasteboard::pasteboardWithName(&NSString::from_str(&name));
        Self(pasteboard, turn)
    }
}

#[cfg(test)]
impl std::ops::Deref for OwnPasteboard {
    type Target = NSPasteboard;

    fn deref(&self) -> &NSPasteboard {
        &self.0
    }
}

#[cfg(test)]
impl Drop for OwnPasteboard {
    fn drop(&mut self) {
        let _: () = unsafe { msg_send![&*self.0, releaseGlobally] };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_accepted_copy_removes_the_old_content_and_spares_a_newer_one() {
        let pasteboard = OwnPasteboard::new();
        let put = |text: &str| {
            pasteboard.clearContents();
            let kind = unsafe { NSPasteboardTypeString };
            pasteboard.setString_forType(&NSString::from_str(text), kind);
        };
        let text = || pasteboard.stringForType(unsafe { NSPasteboardTypeString });
        let png = || pasteboard.dataForType(unsafe { NSPasteboardTypePNG });
        let data = NSData::with_bytes(b"new");

        put("raw");
        let claim = Claim::on(&pasteboard);
        assert!(text().is_none() && png().is_none());
        assert_eq!(
            claim.image_change(&data, &data).unwrap(),
            Some(pasteboard.changeCount())
        );
        assert_eq!(png().unwrap().to_vec(), b"new");
        let tiff = pasteboard.dataForType(unsafe { NSPasteboardTypeTIFF });
        assert_eq!(tiff.unwrap().to_vec(), b"new");

        let claim = Claim::on(&pasteboard);
        put("newer");
        assert!(claim.image_change(&data, &data).unwrap().is_none());
        assert_eq!(text().unwrap().to_string(), "newer");
        assert!(png().is_none());
    }

    #[test]
    fn what_was_there_is_replaced_or_cleared_and_something_newer_is_spared() {
        let pasteboard = OwnPasteboard::new();
        let text = || pasteboard.stringForType(unsafe { NSPasteboardTypeString });
        let old = pasteboard.clearContents();
        let newer = pasteboard.clearContents();
        let clip = |text: &str| Clip::Text(text.into());
        assert_eq!(replace(&pasteboard, old, &clip("late")), Ok(None));
        assert!(text().is_none());
        let after = replace(&pasteboard, newer, &clip("new")).unwrap().unwrap();
        assert_eq!(after, pasteboard.changeCount());
        assert_eq!(text().unwrap().to_string(), "new");
        assert!(clear(&pasteboard, newer).is_none() && text().is_some());
        let cleared = clear(&pasteboard, after);
        assert_eq!(cleared, Some(pasteboard.changeCount()));
        assert!(text().is_none());
    }
}
