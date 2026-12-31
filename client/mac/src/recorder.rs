pub mod file;

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, class, define_class, msg_send};
use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSCursor, NSEvent,
    NSScreenSaverWindowLevel, NSStatusWindowLevel, NSWindow, NSWorkspace,
    NSWorkspaceWillSleepNotification,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_foundation::{
    NSError, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSString, NSTimer, ns_string,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamOutput, SCStreamOutputType,
};
use papershot_core::geometry::{PixelRect, Point, Rect};
use papershot_core::keymap::Platform;
use papershot_core::recorder::area::{Controls, Frame, Options, Setup};
use papershot_core::recorder::{Bar, Command, Edge, Job, Plan, beside, outline};
use papershot_core::settings::{Format, Recording as Settings};
use papershot_core::surface::{Effect, Surface};

use crate::capture::writer::System;
use crate::capture::{self, Display};
use crate::host::{Host, Kind, overlay_window};
use file::{Feed, Message, Sample};

/// Of the system: to list what can be captured, and to start.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Until the first picture nothing says that it records. Not 0: the stream has to find the windows
/// in the list of the system.
const UNSEEN: f64 = 0.002;
const LATE: &str = "The system did not answer.";
/// Of the windows of the chosen area, and of a menu.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const FRAME: Duration = Duration::from_millis(16);

type Observer = (
    Retained<NSNotificationCenter>,
    Retained<ProtocolObject<dyn NSObjectProtocol>>,
);

pub struct Recording {
    feed: Feed,
    bar: Host<Bar>,
    timer: Cell<Option<Retained<NSTimer>>>,
    outline: [Host<Edge>; 4],
    observers: Vec<Observer>,
}

impl Recording {
    pub fn start(
        mtm: MainThreadMarker,
        input: Input,
        job: Job<System>,
        command: fn(Command),
    ) -> Self {
        let (feed, source) = file::queue();
        let Input { display, plan, .. } = input;
        let visible = to_pixels(display, display.visible(mtm));
        let frame = beside(
            plan.area,
            visible,
            display.scale,
            Bar::size(input.settings.format),
        );
        // Before the stream, which leaves these windows out.
        let bar = Host::open(
            mtm,
            Kind::Panel,
            display.to_screen(frame),
            Bar::new(input.settings.format, Platform::Mac),
            move |_, asked| command(asked),
            || {},
        );
        let outline = outline(
            plan.area,
            to_pixels(display, display.frame),
            display.scale,
            Edge::WIDTH,
        )
        .map(|side| {
            let edge = Edge(Rect::default());
            let side = display.to_screen(side);
            let side = Host::open(mtm, Kind::Panel, side, edge, |_, ()| {}, || {});
            if let Some(window) = side.window() {
                window.setIgnoresMouseEvents(true);
                window.setHasShadow(false);
            }
            side
        });
        // Above a selection too: Stop is always there.
        let controls: Vec<_> = own(&bar, &outline)
            .map(|window| {
                window.setLevel(NSScreenSaverWindowLevel + 1);
                window.setAlphaValue(UNSEEN);
                window.windowNumber() as u32
            })
            .collect();
        capture::leave_out(controls.clone());
        // The one of the chosen area stays until the pointer moves.
        NSCursor::arrowCursor().set();
        let to_stream = feed.clone();
        thread::spawn(move || {
            autoreleasepool(|_| {
                job.run(|path, started| {
                    let stream = input.stream(to_stream, &controls)?;
                    let ended = || stream.stop();
                    file::take(path, &plan, &input.settings, &source, started, ended)
                });
            });
        });
        Self {
            observers: observers(display.id, &feed).into(),
            feed,
            bar,
            outline,
            timer: Cell::default(),
        }
    }

    /// The first picture is taken.
    pub fn count(&self, tick: fn()) {
        for window in own(&self.bar, &self.outline) {
            window.setAlphaValue(1.0);
        }
        let tick = RcBlock::new(move |_: NonNull<NSTimer>| tick());
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(1.0, true, &tick);
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            self.timer.set(Some(timer));
        }
    }

    pub fn bar(&self) -> Host<Bar> {
        self.bar.clone()
    }

    /// Nothing more is captured. `keep`: the file is wanted.
    pub fn end(&self, keep: bool) {
        self.close();
        if keep {
            self.feed.end(None);
        } else {
            self.feed.discard();
        }
    }

    pub fn hold(&self, on: bool) {
        self.feed.hold(on);
    }

    fn close(&self) {
        capture::leave_out(Vec::new());
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        self.bar.update(|_| vec![Effect::Close]);
        for side in &self.outline {
            side.update(|_| vec![Effect::Close]);
        }
    }
}

fn own(bar: &Host<Bar>, outline: &[Host<Edge>; 4]) -> impl Iterator<Item = Retained<NSWindow>> {
    let windows = [bar.window()].into_iter();
    windows
        .chain(outline.each_ref().map(Host::window))
        .flatten()
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.close();
        for (center, observer) in &self.observers {
            unsafe { center.removeObserver(observer.as_ref()) };
        }
    }
}

#[derive(Clone, Copy)]
pub enum Front {
    Settings,
    Question,
}

pub struct Stage {
    pub display: Display,
    setup: Cell<Setup>,
    frame: Host<Frame>,
    controls: [Host<Controls>; 4],
    options: RefCell<Option<Host<Options>>>,
    command: fn(Command),
    /// By `Front`: it is there.
    behind: Cell<[bool; 2]>,
}

impl Stage {
    pub fn open(
        mtm: MainThreadMarker,
        display: Display,
        area: PixelRect,
        command: fn(Command),
    ) -> Self {
        let visible = to_pixels(display, display.visible(mtm));
        let setup = Setup::new(Platform::Mac, area, display.size(), visible, display.scale);
        let places = setup.places();
        let frame = display.to_screen(places.frame);
        let window = overlay_window(mtm, frame);
        let frame = Host::open(
            mtm,
            Kind::Overlay(window),
            frame,
            Frame::new(setup),
            move |_, asked| command(asked),
            || {},
        );
        if let Some(window) = frame.window() {
            window.setLevel(NSStatusWindowLevel);
        }
        let mut places = places.controls.into_iter();
        let controls = Controls::all(Platform::Mac, &setup).map(|controls| {
            let place = display.to_screen(places.next().expect("one for each"));
            let window = Host::open(
                mtm,
                Kind::Panel,
                place,
                controls,
                move |_, asked| command(asked),
                || {},
            );
            above_area(&window);
            window
        });
        if let Some(window) = frame.window() {
            window.makeKeyWindow();
        }
        Self {
            display,
            setup: Cell::new(setup),
            frame,
            controls,
            options: RefCell::default(),
            command,
            behind: Cell::default(),
        }
    }

    pub fn area(&self) -> PixelRect {
        self.setup.get().area()
    }

    pub fn windows(&self) -> Vec<u32> {
        let mut windows = vec![self.frame.window()];
        windows.extend(self.controls.iter().map(Host::window));
        windows.extend(self.options.borrow().iter().map(Host::window));
        let number = |window: Retained<NSWindow>| window.windowNumber() as u32;
        windows.into_iter().flatten().map(number).collect()
    }

    pub fn is_visible(&self) -> bool {
        self.behind.get() == [false; 2]
    }

    pub fn has_options(&self) -> bool {
        self.options.borrow().is_some()
    }

    /// Out of sight while `front` is `there`.
    pub fn give_way(&self, front: Front, there: bool) {
        let was_visible = self.is_visible();
        let mut behind = self.behind.get();
        behind[front as usize] = there;
        self.behind.set(behind);
        if self.is_visible() == was_visible {
            return;
        }
        let mut windows = vec![self.frame.window()];
        windows.extend(self.controls.iter().map(Host::window));
        for window in windows.into_iter().flatten() {
            if was_visible {
                window.orderOut(None);
            } else {
                window.orderFrontRegardless();
            }
        }
        if let Some(window) = self.frame.window()
            && !was_visible
        {
            window.makeKeyWindow();
        }
    }

    pub fn apply(
        &self,
        mtm: MainThreadMarker,
        asked: &Command,
        settings: impl FnOnce() -> Settings,
    ) {
        let mut setup = self.setup.get();
        let moved = match asked {
            Command::Follow { centred } => setup.follow(pointer(self.display), *centred),
            asked => setup.apply(asked),
        };
        self.setup.set(setup);
        if !moved {
            return;
        }
        let places = setup.places();
        self.frame.update(|frame| frame.show(&setup));
        put(&self.frame, self.display, places.frame);
        for (window, place) in self.controls.iter().zip(places.controls) {
            window.update(|controls| controls.show(&setup));
            put(window, self.display, place);
        }
        let mut options = self.options.borrow_mut();
        match (places.options, &*options) {
            (Some(place), Some(window)) => put(window, self.display, place),
            (Some(place), None) => {
                let command = self.command;
                let window = Host::open(
                    mtm,
                    Kind::Panel,
                    self.display.to_screen(place),
                    Options::new(Platform::Mac, settings(), default_microphone()),
                    move |_, asked| command(asked),
                    || {},
                );
                above_area(&window);
                options.replace(window);
            }
            (None, Some(window)) => {
                window.update(|_| vec![Effect::Close]);
                options.take();
            }
            (None, None) => {}
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.frame.update(|_| vec![Effect::Close]);
        for window in &self.controls {
            window.update(|_| vec![Effect::Close]);
        }
        if let Some(options) = self.options.take() {
            options.update(|_| vec![Effect::Close]);
        }
    }
}

/// A click on the area must not bring it before them.
fn above_area<S: Surface + 'static>(window: &Host<S>) {
    if let Some(window) = window.window() {
        window.setLevel(NSStatusWindowLevel + 1);
        window.setHasShadow(true);
    }
}

fn put<S: Surface + 'static>(window: &Host<S>, display: Display, place: PixelRect) {
    if let Some(window) = window.window() {
        window.setFrame_display(display.to_screen(place), true);
    }
}

/// In pixels of `display`, also beside it.
fn pointer(display: Display) -> Point {
    let mouse = NSEvent::mouseLocation();
    let top = display.frame.origin.y + display.frame.size.height;
    Point::new(
        (mouse.x - display.frame.origin.x) * display.scale,
        (top - mouse.y) * display.scale,
    )
}

/// Screen points, y up, to pixels of the display.
fn to_pixels(display: Display, screen: NSRect) -> PixelRect {
    let pixels = |points: f64| (points * display.scale).round();
    let top = display.frame.origin.y + display.frame.size.height;
    PixelRect {
        x: pixels(screen.origin.x - display.frame.origin.x) as i32,
        y: pixels(top - screen.origin.y - screen.size.height) as i32,
        width: pixels(screen.size.width) as u32,
        height: pixels(screen.size.height) as u32,
    }
}

/// What ends a recording from outside, beside the stream itself.
fn observers(display: u32, feed: &Feed) -> [Observer; 2] {
    let screens = feed.clone();
    let unplugged = RcBlock::new(move |_: NonNull<NSNotification>| {
        let mtm = MainThreadMarker::new().expect("posted on the main thread");
        if !Display::all(mtm).iter().any(|one| one.id == display) {
            screens.end(Some("The display was disconnected.".into()));
        }
    });
    let sleeping = feed.clone();
    let asleep = RcBlock::new(move |_: NonNull<NSNotification>| {
        sleeping.end(Some("The Mac went to sleep.".into()));
    });
    let of_application = NSNotificationCenter::defaultCenter();
    let of_system = NSWorkspace::sharedWorkspace().notificationCenter();
    unsafe {
        let screens = of_application.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &unplugged,
        );
        let sleep = of_system.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceWillSleepNotification),
            None,
            None,
            &asleep,
        );
        [(of_application, screens), (of_system, sleep)]
    }
}

pub struct Input {
    pub display: Display,
    pub plan: Plan,
    pub settings: Settings,
    /// Numbers of the windows of the chosen area, which have just closed.
    pub leaving: Vec<u32>,
}

impl Input {
    fn configuration(&self) -> Retained<SCStreamConfiguration> {
        const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
        let Plan {
            area,
            size,
            frame_rate,
            ..
        } = self.plan;
        let scale = self.display.scale;
        let points = |pixels: f64| pixels / scale;
        let sound = self.settings.format == Format::Mp4;
        unsafe {
            let configuration = SCStreamConfiguration::new();
            configuration.setSourceRect(CGRect::new(
                CGPoint::new(points(area.x.into()), points(area.y.into())),
                CGSize::new(points(area.width.into()), points(area.height.into())),
            ));
            configuration.setWidth(size.width as usize);
            configuration.setHeight(size.height as usize);
            configuration.setPreservesAspectRatio(false);
            configuration.setMinimumFrameInterval(CMTime::new(1, frame_rate.into()));
            // The system draws the clicks only into this format.
            configuration.setPixelFormat(BGRA);
            configuration.setColorSpaceName(kCGColorSpaceSRGB);
            configuration.setShowsCursor(self.settings.cursor);
            configuration.setShowMouseClicks(self.settings.click_highlight);
            if sound && self.settings.system_sound {
                configuration.setCapturesAudio(true);
                configuration.setExcludesCurrentProcessAudio(true);
                configuration.setSampleRate(48_000);
                configuration.setChannelCount(2);
            }
            if sound && let Some(device) = &self.settings.microphone {
                configuration.setCaptureMicrophone(true);
                configuration.setMicrophoneCaptureDeviceID(Some(&NSString::from_str(device)));
            }
            configuration
        }
    }

    /// `None`: the system does not list all of `controls` yet.
    fn filter(&self, controls: &[u32]) -> Result<Option<Filter>, String> {
        let (answer, found) = mpsc::channel();
        let (id, controls) = (self.display.id, controls.to_vec());
        let list = RcBlock::new(
            move |content: *mut SCShareableContent, error: *mut NSError| {
                let content = unsafe { content.as_ref() };
                let content = content.ok_or_else(|| capture::message(error));
                let filter =
                    content.map(|content| capture::filter(content, id, &controls).map(Filter));
                let _ = answer.send(filter);
            },
        );
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(false, false, &list);
        }
        found.recv_timeout(START_TIMEOUT).map_err(|_| LATE)?
    }

    fn stream(&self, feed: Feed, controls: &[u32]) -> Result<Stream, String> {
        if self.settings.format == Format::Mp4
            && let Some(id) = &self.settings.microphone
            && !is_connected(id)
        {
            return Err(
                "The microphone chosen in Settings is not connected. Choose another one or turn it off."
                    .into(),
            );
        }
        let since = Instant::now();
        while capture::is_shown(&self.leaving) && since.elapsed() < CLOSE_TIMEOUT {
            thread::sleep(FRAME);
        }
        let filter = loop {
            if let Some(Filter(filter)) = self.filter(controls)? {
                break filter;
            }
            if since.elapsed() > START_TIMEOUT {
                return Err(LATE.into());
            }
            thread::sleep(FRAME);
        };

        let receiver = Output::new(feed);
        let queue = DispatchQueue::new("recording", None);
        unsafe {
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &self.configuration(),
                Some(ProtocolObject::from_ref(&*receiver)),
            );
            let sound = self.settings.format == Format::Mp4;
            let mut kinds = vec![SCStreamOutputType::Screen];
            if sound && self.settings.system_sound {
                kinds.push(SCStreamOutputType::Audio);
            }
            if sound && self.settings.microphone.is_some() {
                kinds.push(SCStreamOutputType::Microphone);
            }
            for kind in kinds {
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(
                        ProtocolObject::from_ref(&*receiver),
                        kind,
                        Some(&queue),
                    )
                    .map_err(|error| error.localizedDescription().to_string())?;
            }
            let (answer, started) = mpsc::channel();
            let start = RcBlock::new(move |error: *mut NSError| {
                const MICROPHONE: isize = -3820;
                let error = error.as_ref().map(|found| match found.code() {
                    MICROPHONE => "The microphone could not be started.".into(),
                    _ => capture::message(error),
                });
                let _ = answer.send(error);
            });
            stream.startCaptureWithCompletionHandler(Some(&start));
            let stream = Stream {
                stream,
                _receiver: receiver,
                _queue: queue,
            };
            match started.recv_timeout(START_TIMEOUT) {
                Ok(None) => Ok(stream),
                Ok(Some(error)) => Err(error),
                Err(_) => {
                    stream.stop();
                    Err(LATE.into())
                }
            }
        }
    }
}

struct Filter(Retained<SCContentFilter>);

// Immutable, and handed over once.
unsafe impl Send for Filter {}

struct Stream {
    stream: Retained<SCStream>,
    /// The stream does not keep its delegate.
    _receiver: Retained<Output>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Stream {
    fn stop(&self) {
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "ShotStreamOutput"]
    #[ivars = Feed]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn received(&self, _: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            let sample = Sample(sample.into());
            let message = match kind {
                SCStreamOutputType::Audio => Message::Sound(sample),
                SCStreamOutputType::Microphone => Message::Microphone(sample),
                _ => Message::Screen(sample),
            };
            self.ivars().send(message);
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _: &SCStream, error: &NSError) {
            /// The user ended it in the menu bar of the system.
            const USER_STOPPED: isize = -3817;
            let why = error.localizedDescription().to_string();
            self.ivars()
                .end((error.code() != USER_STOPPED).then_some(why));
        }
    }
);

impl Output {
    fn new(feed: Feed) -> Retained<Self> {
        let this = Self::alloc().set_ivars(feed);
        unsafe { msg_send![super(this), init] }
    }
}

fn is_connected(microphone: &str) -> bool {
    let id = NSString::from_str(microphone);
    let device: Option<Retained<AnyObject>> =
        unsafe { msg_send![class!(AVCaptureDevice), deviceWithUniqueID: &*id] };
    device.is_some()
}

fn default_microphone() -> Option<String> {
    unsafe {
        let device: Option<Retained<AnyObject>> =
            msg_send![class!(AVCaptureDevice), defaultDeviceWithMediaType: ns_string!("soun")];
        let id: Retained<NSString> = msg_send![&*device?, uniqueID];
        Some(id.to_string())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Unasked,
    Refused,
    Allowed,
}

pub fn microphone_access() -> Access {
    let status: isize = unsafe {
        msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: ns_string!("soun")]
    };
    match status {
        0 => Access::Unasked,
        3 => Access::Allowed,
        _ => Access::Refused,
    }
}

/// Asks the user. `answered` runs on the main thread.
pub fn ask_for_microphone(answered: fn(bool)) {
    let answer = RcBlock::new(move |allowed: Bool| {
        DispatchQueue::main().exec_async(move || answered(allowed.as_bool()));
    });
    unsafe {
        let _: () = msg_send![class!(AVCaptureDevice), requestAccessForMediaType: ns_string!("soun"), completionHandler: &*answer];
    }
}
