pub mod writer;

use std::sync::{Arc, Mutex};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSEvent, NSPopUpMenuWindowLevel, NSScreen,
    NSWorkspace,
};
use objc2_core_foundation::{CFDictionary, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBlendMode, CGColorSpace, CGContext, CGDirectDisplayID,
    CGDisplayBounds, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
    CGPreflightScreenCaptureAccess, CGRectIntersection, CGRectMakeWithDictionaryRepresentation,
    CGRequestScreenCaptureAccess, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGColorSpaceSRGB, kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer,
    kCGWindowNumber, kCGWindowOwnerPID,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSPoint, NSRect, NSSize, NSString, NSURL, ns_string,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCWindow,
};
use papershot_core::canvas::Image;
use papershot_core::geometry::{PixelRect, PixelSize, Point, Rect};
use papershot_core::overlay::WindowTarget;

pub fn allowed() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// `false`: the user was shown where to allow it.
pub fn allowed_or_ask(mtm: MainThreadMarker) -> bool {
    if allowed() {
        return true;
    }
    crate::host::front::activate(&NSApplication::sharedApplication(mtm));
    let alert = NSAlert::new(mtm);
    alert.setMessageText(ns_string!(concat!(
        "Allow ",
        env!("APP_NAME"),
        " to capture your screen."
    )));
    alert.setInformativeText(ns_string!(concat!(
        "Turn on ",
        env!("APP_NAME"),
        " in Screen & System Audio Recording. If it is already on, quit and reopen ",
        env!("APP_NAME"),
        "."
    )));
    alert.addButtonWithTitle(ns_string!("Open System Settings"));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    if alert.runModal() == NSAlertFirstButtonReturn {
        // Puts the application on the list of the settings pane.
        CGRequestScreenCaptureAccess();
        open_privacy(ns_string!("Privacy_ScreenCapture"));
    }
    false
}

pub fn open_privacy(pane: &NSString) {
    let all = ns_string!("x-apple.systempreferences:com.apple.preference.security?");
    if let Some(pane) = NSURL::URLWithString(&all.stringByAppendingString(pane)) {
        NSWorkspace::sharedWorkspace().openURL(&pane);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Display {
    pub id: CGDirectDisplayID,
    /// Screen points, y up.
    pub frame: NSRect,
    pub scale: f64,
}

impl Display {
    pub fn all(mtm: MainThreadMarker) -> Vec<Self> {
        let screens = NSScreen::screens(mtm);
        let display = |screen: &NSScreen| {
            let id = screen
                .deviceDescription()
                .objectForKey(ns_string!("NSScreenNumber"))?;
            Some(Self {
                id: id.downcast_ref::<NSNumber>()?.as_u32(),
                frame: screen.frame(),
                scale: screen.backingScaleFactor(),
            })
        };
        screens
            .iter()
            .filter_map(|screen| display(&screen))
            .collect()
    }

    pub fn current(mtm: MainThreadMarker) -> Option<Self> {
        let all = Self::all(mtm);
        let with_pointer = all.iter().find(|display| display.pointer().is_some());
        with_pointer.or(all.first()).copied()
    }

    pub fn screen(&self, mtm: MainThreadMarker) -> Option<Retained<NSScreen>> {
        let mut screens = NSScreen::screens(mtm).into_iter();
        screens.find(|screen| screen.frame() == self.frame)
    }

    pub fn pointer(&self) -> Option<Point> {
        let mouse = NSEvent::mouseLocation();
        let at = Point::new(
            (mouse.x - self.frame.origin.x) * self.scale,
            (self.frame.origin.y + self.frame.size.height - mouse.y) * self.scale,
        );
        let inside = at.x >= 0.0
            && at.x < self.frame.size.width * self.scale
            && at.y >= 0.0
            && at.y < self.frame.size.height * self.scale;
        inside.then_some(at)
    }

    /// In the global space of CoreGraphics: points, y down.
    pub fn to_global(self, at: Point) -> CGPoint {
        let origin = CGDisplayBounds(self.id).origin;
        CGPoint::new(origin.x + at.x / self.scale, origin.y + at.y / self.scale)
    }

    pub fn size(&self) -> PixelSize {
        PixelSize {
            width: (self.frame.size.width * self.scale).round() as u32,
            height: (self.frame.size.height * self.scale).round() as u32,
        }
    }

    /// Pixels of the display to screen points, y up.
    pub fn to_screen(self, area: PixelRect) -> NSRect {
        let points = |pixels: f64| pixels / self.scale;
        let (width, height) = (points(area.width.into()), points(area.height.into()));
        let top = self.frame.origin.y + self.frame.size.height;
        NSRect::new(
            NSPoint::new(
                self.frame.origin.x + points(area.x.into()),
                top - points(area.y.into()) - height,
            ),
            NSSize::new(width, height),
        )
    }

    /// Without the menu bar and the Dock.
    pub fn visible(&self, mtm: MainThreadMarker) -> NSRect {
        let screens = NSScreen::screens(mtm);
        let screen = screens.iter().find(|screen| screen.frame() == self.frame);
        screen.map_or(self.frame, |screen| screen.visibleFrame())
    }

    fn area(&self, global: CGRect) -> PixelRect {
        let origin = CGDisplayBounds(self.id).origin;
        let rect = Rect::new(
            (global.origin.x - origin.x) * self.scale,
            (global.origin.y - origin.y) * self.scale,
            global.size.width * self.scale,
            global.size.height * self.scale,
        );
        PixelRect::covering(rect).within(self.size())
    }
}

pub struct Shot {
    pub display: Display,
    pub image: Image,
    /// Windows of applications, front to back.
    pub windows: Vec<WindowTarget>,
}

type Done = Box<dyn FnOnce(Result<Vec<Shot>, String>) + Send>;

struct Pending {
    left: usize,
    shots: Vec<Shot>,
    done: Option<Done>,
}

impl Pending {
    fn new(
        left: usize,
        done: impl FnOnce(Result<Vec<Shot>, String>) + Send + 'static,
    ) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            left,
            shots: Vec::new(),
            done: Some(Box::new(done)),
        }))
    }

    fn finish(&mut self, result: Result<Shot, String>) {
        self.left -= 1;
        let result = match result {
            Ok(shot) => {
                self.shots.push(shot);
                if self.left > 0 {
                    return;
                }
                Ok(std::mem::take(&mut self.shots))
            }
            Err(error) => Err(error),
        };
        if let Some(done) = self.done.take() {
            DispatchQueue::main().exec_async(move || done(result));
        }
    }
}

/// Asking for a new filter takes longer than the picture itself. With what it leaves out.
struct Kept(Display, Vec<u32>, Retained<SCContentFilter>);

// Immutable, and ScreenCaptureKit hands it between its own queues.
unsafe impl Send for Kept {}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

/// Numbers of the windows of the recording in progress. A picture of the screen has none of them:
/// frozen under a selection it would bring them into the recording.
static CONTROLS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub fn leave_out(controls: Vec<u32>) {
    *CONTROLS.lock().unwrap() = controls;
}

/// One frame of every display. `done` runs on the main thread.
pub fn capture(
    displays: Vec<Display>,
    done: impl FnOnce(Result<Vec<Shot>, String>) + Send + 'static,
) {
    let kept: Option<Vec<_>> = {
        let kept = KEPT.lock().unwrap();
        let controls = CONTROLS.lock().unwrap();
        let of = |display: &Display| {
            let mut kept = kept.iter();
            kept.find(|kept| kept.0 == *display && kept.1 == *controls)
        };
        let filters = displays.iter().map(|display| Some(of(display)?.2.clone()));
        filters.collect()
    };
    let Some(filters) = kept else {
        return capture_anew(displays, done);
    };
    let again = displays.clone();
    let pending = Pending::new(displays.len(), move |result| match result {
        // The displays may have changed under the filter.
        Err(_) => capture_anew(again, done),
        shots => done(shots),
    });
    let windows = targets();
    for (display, filter) in displays.into_iter().zip(filters) {
        shoot(display, &windows, &filter, &pending);
    }
}

fn capture_anew(
    displays: Vec<Display>,
    done: impl FnOnce(Result<Vec<Shot>, String>) + Send + 'static,
) {
    let windows = targets();
    let controls = CONTROLS.lock().unwrap().clone();
    let pending = Pending::new(displays.len(), done);
    let found = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let content = unsafe { content.as_ref() };
            // Those from before a recording serve again after it.
            KEPT.lock()
                .unwrap()
                .retain(|kept| !controls.is_empty() && kept.1.is_empty());
            for &display in &displays {
                let filter = content.and_then(|content| filter(content, display.id, &controls));
                let Some(filter) = filter else {
                    pending.lock().unwrap().finish(Err(message(error)));
                    continue;
                };
                shoot(display, &windows, &filter, &pending);
                let kept = Kept(display, controls.clone(), filter);
                KEPT.lock().unwrap().push(kept);
            }
        },
    );
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, false, &found,
        );
    }
}

/// Without the windows `left_out`. `None`: the display is not there, or one of them is not listed
/// yet.
pub fn filter(
    content: &SCShareableContent,
    id: CGDirectDisplayID,
    left_out: &[u32],
) -> Option<Retained<SCContentFilter>> {
    unsafe {
        let displays = content.displays();
        let display = displays
            .iter()
            .find(|d: &Retained<SCDisplay>| d.displayID() == id)?;
        let windows = content.windows();
        let windows: Vec<_> = windows
            .iter()
            .filter(|window: &Retained<SCWindow>| left_out.contains(&window.windowID()))
            .collect();
        (windows.len() == left_out.len()).then(|| {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_retained_slice(&windows),
            )
        })
    }
}

fn shoot(
    display: Display,
    windows: &[Target],
    filter: &SCContentFilter,
    pending: &Arc<Mutex<Pending>>,
) {
    let size = display.size();
    let windows: Vec<_> = windows
        .iter()
        .filter_map(|target| {
            let bounds = display.area(target.bounds);
            (bounds.width > 0 && bounds.height > 0).then(|| WindowTarget {
                id: target.id as usize,
                bounds,
                area: display.area(target.area),
            })
        })
        .collect();
    let pending = pending.clone();
    let captured = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
        let image = unsafe { image.as_ref() }.and_then(|image| pixels(image, size));
        let shot = image.ok_or_else(|| message(error)).map(|image| Shot {
            display,
            image,
            windows: windows.clone(),
        });
        pending.lock().unwrap().finish(shot);
    });
    unsafe {
        let configuration = SCStreamConfiguration::new();
        configuration.setWidth(size.width as usize);
        configuration.setHeight(size.height as usize);
        configuration.setShowsCursor(false);
        configuration.setColorSpaceName(kCGColorSpaceSRGB);
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
            filter,
            &configuration,
            Some(&captured),
        );
    }
}

pub fn capture_window(
    id: u32,
    displays: Vec<Display>,
    done: impl FnOnce(Option<(Image, f64, PixelRect)>) + Send + 'static,
) {
    /// Points around the window for its shadow and attached windows: `contentRect` is without them,
    /// and in a smaller picture everything shrinks.
    const ROOM: f64 = 512.0;
    let done = Mutex::new(Some(done));
    let found = RcBlock::new(
        move |content: *mut SCShareableContent, _: *mut NSError| unsafe {
            let Some(done) = done.lock().unwrap().take() else {
                return;
            };
            let window = content.as_ref().and_then(|content| {
                content
                    .windows()
                    .iter()
                    .find(|window| window.windowID() == id)
            });
            let Some(window) = window else {
                return DispatchQueue::main().exec_async(move || done(None));
            };
            let filter = SCContentFilter::initWithDesktopIndependentWindow(
                SCContentFilter::alloc(),
                &window,
            );
            // ScreenCaptureKit can report 2x for a window drawn at 1x across a display boundary.
            let frame = window.frame();
            let scale = displays
                .iter()
                .filter_map(|display| {
                    let overlap = CGRectIntersection(frame, CGDisplayBounds(display.id)).size;
                    let area = overlap.width * overlap.height;
                    (area > 0.0).then_some((area, display.scale))
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map_or_else(|| f64::from(filter.pointPixelScale()), |(_, scale)| scale);
            if scale <= 0.0 {
                return DispatchQueue::main().exec_async(move || done(None));
            }
            let done = Mutex::new(Some(done));
            let captured = RcBlock::new(move |image: *mut CGImage, _: *mut NSError| {
                let picture = image.as_ref().and_then(|image| {
                    let size = PixelSize {
                        width: CGImage::width(Some(image)) as u32,
                        height: CGImage::height(Some(image)) as u32,
                    };
                    let image = pixels(image, size)?;
                    let area = drawn(&image)?;
                    Some((image, scale, area))
                });
                if let Some(done) = done.lock().unwrap().take() {
                    DispatchQueue::main().exec_async(move || done(picture));
                }
            });
            let size = filter.contentRect().size;
            let configuration = SCStreamConfiguration::new();
            configuration.setWidth(((size.width + ROOM) * scale).round() as usize);
            configuration.setHeight(((size.height + ROOM) * scale).round() as usize);
            configuration.setShowsCursor(false);
            configuration.setIgnoreShadowsSingleWindow(false);
            configuration.setIgnoreGlobalClipSingleWindow(true);
            configuration.setIncludeChildWindows(true);
            configuration.setShouldBeOpaque(false);
            configuration.setColorSpaceName(kCGColorSpaceSRGB);
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &filter,
                &configuration,
                Some(&captured),
            );
        },
    );
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, false, &found,
        );
    }
}

fn drawn(image: &Image) -> Option<PixelRect> {
    let (mut left, mut right) = (usize::MAX, 0);
    let (mut top, mut bottom) = (None, 0);
    let rows = image.pixels.chunks_exact(image.size.width as usize * 4);
    for (y, row) in rows.enumerate() {
        let row = row.as_chunks::<4>().0;
        let Some(first) = row.iter().position(|pixel| pixel[3] != 0) else {
            continue;
        };
        let last = row.iter().rposition(|pixel| pixel[3] != 0)?;
        (left, right) = (left.min(first), right.max(last + 1));
        top.get_or_insert(y);
        bottom = y + 1;
    }
    let top = top?;
    Some(PixelRect {
        x: left as i32,
        y: top as i32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

pub fn message(error: *mut NSError) -> String {
    match unsafe { error.as_ref() } {
        Some(error) => error.localizedDescription().to_string(),
        None => "The display is not available.".to_owned(),
    }
}

fn pixels(image: &CGImage, size: PixelSize) -> Option<Image> {
    const BGRA: u32 =
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    let (width, height) = (size.width as usize, size.height as usize);
    let mut pixels = vec![0; width * height * 4];
    // The context writes to `pixels` and is gone before they move.
    unsafe {
        let space = CGColorSpace::with_name(Some(kCGColorSpaceSRGB));
        let context = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            space.as_deref(),
            BGRA,
        )?;
        CGContext::set_blend_mode(Some(&context), CGBlendMode::Copy);
        let whole = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
        CGContext::draw_image(Some(&context), whole, Some(image));
    }
    Some(Image::new(size, pixels))
}

/// Process and global bounds of the windows of other applications, front to back.
pub fn windows() -> Vec<(i32, CGRect)> {
    let own = std::process::id() as i32;
    let ordinary = |window: &Listed| window.layer == 0 && window.owner != own;
    let windows = window_list().into_iter().filter(ordinary);
    windows
        .map(|window| (window.owner, window.bounds))
        .collect()
}

/// Whether one of these windows, or a menu of this application, is still on the screen.
pub fn is_shown(windows: &[u32]) -> bool {
    let own = std::process::id() as i32;
    let menu = |window: &Listed| window.owner == own && window.layer == NSPopUpMenuWindowLevel;
    let mut listed = window_list().into_iter();
    listed.any(|window| menu(&window) || windows.contains(&window.id))
}

#[derive(Clone, Copy)]
struct Target {
    id: u32,
    bounds: CGRect,
    area: CGRect,
}

/// Front to back. On the main thread.
fn targets() -> Vec<Target> {
    let list = window_list();
    let app = MainThreadMarker::new().map(NSApplication::sharedApplication);
    // The tab belongs to the window beside it.
    let parent = |id: u32| {
        let window = app.as_ref()?.windowWithWindowNumber(id as isize)?;
        let parent = window.parentWindow()?.windowNumber() as u32;
        list.iter().find(|window| window.id == parent)
    };
    let ordinary = list.iter().filter(|window| window.layer == 0);
    ordinary
        .map(|window| {
            let whole = parent(window.id).unwrap_or(window);
            Target {
                id: whole.id,
                bounds: window.bounds,
                area: whole.bounds,
            }
        })
        .collect()
}

struct Listed {
    owner: i32,
    id: u32,
    layer: isize,
    bounds: CGRect,
}

fn window_list() -> Vec<Listed> {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, kCGNullWindowID) else {
        return Vec::new();
    };
    let list = CFRetained::as_ptr(&list).cast::<NSArray<NSDictionary<NSString, AnyObject>>>();
    // Toll-free bridged, and `list` lives to the end of the function.
    let list = unsafe { list.as_ref() };
    let read = |window: &NSDictionary<NSString, AnyObject>| unsafe {
        let number = |key: &objc2_core_foundation::CFString| {
            let value = window.objectForKey(AsRef::<NSString>::as_ref(key))?;
            value.downcast::<NSNumber>().ok()
        };
        let owner = number(kCGWindowOwnerPID)?.as_i32();
        if number(kCGWindowAlpha)?.as_f64() <= 0.0 {
            return None;
        }
        let layer = number(kCGWindowLayer)?.as_isize();
        let id = number(kCGWindowNumber)?.as_u32();
        let value = window.objectForKey(AsRef::<NSString>::as_ref(kCGWindowBounds))?;
        let value = &*(&raw const *value).cast::<CFDictionary>();
        let mut rect = CGRect::ZERO;
        CGRectMakeWithDictionaryRepresentation(Some(value), &mut rect).then_some(Listed {
            owner,
            id,
            layer,
            bounds: rect,
        })
    };
    list.iter().filter_map(|window| read(&window)).collect()
}
