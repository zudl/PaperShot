pub mod video;

use std::cell::{Cell, OnceCell, RefCell};
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use block2::RcBlock;
use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSScreen, NSView};
use objc2_av_foundation::{AVPlayer, AVPlayerLayer, AVPlayerStatus};
use objc2_core_graphics::CGMutablePath;
use objc2_core_media::{CMTime, kCMTimeZero};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CAShapeLayer, CATransaction, kCAFillRuleEvenOdd};
use papershot_core::canvas::Image;
use papershot_core::ear::Ear;
use papershot_core::editor::trim::{self, Command, Media as _, Range, Store, THUMB, Trim};
use papershot_core::geometry::{Rect, Size};
use papershot_core::gif::{self, Player};
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::surface::{Effect, Window as _};

use crate::app;
use crate::canvas::CoreText;
use crate::capture::Display;
use crate::capture::writer::resize;
use crate::ear;
use crate::editor;
use crate::host::{Host, Kind};

pub type Samples = Arc<[video::Sample]>;
pub type Opened = trim::Opened<Samples>;

/// On `display`, else on that of the active window.
pub fn open(
    mtm: MainThreadMarker,
    display: Option<Display>,
    opened: Opened,
    keys: Rc<Keymap>,
    store: impl Fn(&Opened, Store) + 'static,
    command: impl Fn(&Host<Trim>, Command) + 'static,
    closed: impl Fn() + 'static,
) -> io::Result<Host<Trim>> {
    let path = opened.item.source();
    let size = opened.item.meta.size;
    let surface = Trim::new(
        Platform::Mac,
        keys,
        opened.timeline.clone(),
        opened.item.clone(),
    );
    let initial = surface.current();
    let media = Rc::new(RefCell::new(None::<Media>));
    let title = path.file_stem().unwrap_or_default().to_string_lossy();
    let screen = display.and_then(|display| display.screen(mtm));
    let screen = screen.or_else(|| NSScreen::mainScreen(mtm));
    let scale = screen
        .as_ref()
        .map_or(1.0, |screen| screen.backingScaleFactor());
    let fit = |_, room| Trim::window_size(size, scale, room);
    let frame = editor::beside_others(mtm, editor::centred_on(screen, Size::default(), fit));
    let kind = Kind::Capture { title: &title };
    let tab: Rc<OnceCell<Host<Ear>>> = Rc::default();
    let dragged = tab.clone();
    let command = {
        let media = media.clone();
        let opened = opened.clone();
        move |host: &Host<Trim>, asked| match trim::run(host, &media, asked) {
            Some(Command::Store(asked)) => store(&opened, asked),
            Some(Command::Drag(file)) => {
                if let Some(tab) = dragged.get() {
                    tab.update(|ear| ear.drag(file));
                }
            }
            Some(asked) => command(host, asked),
            None => {}
        }
    };
    let gone = tab.clone();
    let closed = move || {
        if let Some(tab) = gone.get() {
            tab.close();
        }
        closed();
    };
    let host = Host::open(mtm, kind, frame, surface, command, closed);
    show_strip(&host, mtm, opened.clone())?;
    let mut player = if let Some(samples) = opened.movie {
        Media::Video(Video {
            player: unsafe { AVPlayer::playerWithURL(&video::url(&path), mtm) },
            samples,
            seeking: Rc::default(),
            view: None,
        })
    } else {
        match Player::start(path, opened.timeline, opened.hold, show_on(&host, mtm)) {
            Ok(gif) => Media::Gif(gif),
            Err(error) => {
                host.update(|_| vec![Effect::Close]);
                return Err(error);
            }
        }
    };
    let mut shown = None;
    if let Some(window) = host.window() {
        window.setContentMinSize(editor::ns_size(Trim::SMALLEST));
        if let Media::Video(Video { player, .. }) = &player
            && let Some(view) = window.contentView()
        {
            let bounds = view.bounds().size;
            // Its picture stays in the middle of it in every size of the window.
            let area = Trim::between(Size {
                width: bounds.width,
                height: bounds.height,
            });
            let frame = NSRect::new(
                NSPoint::new(area.x, area.y),
                NSSize::new(area.width, area.height),
            );
            let picture: Retained<Picture> =
                unsafe { msg_send![Picture::alloc(mtm), initWithFrame: frame] };
            picture.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            let layer = unsafe { AVPlayerLayer::playerLayerWithPlayer(Some(player)) };
            picture.setLayer(Some(&layer));
            picture.setWantsLayer(true);
            view.addSubview(&picture);
            shown = Some(picture);
        }
    }
    if let Media::Video(video) = &mut player {
        video.view = shown;
    }
    player.seek(initial);
    *media.borrow_mut() = Some(player);
    let trim = host.clone();
    let attached = ear::attach(mtm, &host, move |asked| {
        trim.update(|trim| trim.pull(asked, &CoreText));
    });
    if let Some(attached) = attached {
        let _ = tab.set(attached);
    }
    Ok(host)
}

define_class!(
    /// Of the player. The pointer goes to the surface below it.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShotPicture"]
    struct Picture;

    impl Picture {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

impl Picture {
    /// `hole`: of the window, in pixels.
    fn leave_out(&self, hole: Option<(Rect, f64)>) {
        let (Some(layer), Some(window)) = (self.layer(), self.window()) else {
            return;
        };
        let mask = hole.map(|(hole, radius)| {
            let scale = window.backingScaleFactor();
            let hole = NSRect::new(
                NSPoint::new(hole.x / scale, hole.y / scale),
                NSSize::new(hole.width / scale, hole.height / scale),
            );
            // The surface is the view around it.
            let around = unsafe { self.superview() };
            let hole = self.convertRect_fromView(hole, around.as_deref());
            let all = self.bounds();
            let path = CGMutablePath::new();
            let radius = radius / scale;
            unsafe {
                CGMutablePath::add_rect(Some(&path), std::ptr::null(), all);
                CGMutablePath::add_rounded_rect(
                    Some(&path),
                    std::ptr::null(),
                    hole,
                    radius,
                    radius,
                );
            }
            let mask = CAShapeLayer::new();
            mask.setFillRule(unsafe { kCAFillRuleEvenOdd });
            mask.setPath(Some(&path));
            mask
        });
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        unsafe { layer.setMask(mask.as_deref().map(|mask| &**mask)) };
        CATransaction::commit();
    }
}

/// Without them the strip stays empty, and still cuts.
fn show_strip(host: &Host<Trim>, mtm: MainThreadMarker, opened: Opened) -> io::Result<()> {
    let host = MainThreadBound::new(host.clone(), mtm);
    let work = move || {
        let path = opened.item.source();
        let shrink = |image: &Image| resize(image, trim::thumb(image.size));
        let strip = match &opened.movie {
            Some(_) => video::strip(&path, &opened.timeline, THUMB),
            None => gif::strip(&path, &opened.timeline, shrink).unwrap_or_default(),
        };
        DispatchQueue::main().exec_async(move || {
            let window = host.get(MainThreadMarker::new().unwrap());
            window.update(|surface| surface.show_strip(strip));
        });
    };
    thread::Builder::new()
        .name("strip".into())
        .spawn(work)
        .map(drop)
}

fn show_on(host: &Host<Trim>, mtm: MainThreadMarker) -> impl Fn(io::Result<Image>) + Send + use<> {
    let host = Arc::new(MainThreadBound::new(host.clone(), mtm));
    move |picture| {
        let host = host.clone();
        DispatchQueue::main().exec_async(move || {
            let window = host.get(MainThreadMarker::new().unwrap());
            match picture {
                Ok(picture) => window.update(|surface| surface.picture(picture)),
                Err(error) if window.window().is_some() => {
                    app::fail("Could not preview the recording.", error.to_string());
                }
                Err(_) => {}
            }
        });
    }
}

enum Media {
    Video(Video),
    Gif(Player),
}

struct Video {
    player: Retained<AVPlayer>,
    samples: Samples,
    seeking: Rc<Seeking>,
    /// Once it is in the window.
    view: Option<Retained<Picture>>,
}

/// A seek ends the one before it: under a moving handle none would come to its picture.
#[derive(Default)]
struct Seeking {
    busy: Cell<bool>,
    next: Cell<Option<CMTime>>,
}

impl Video {
    fn seek(&self, at: u64) {
        let to = video::seek_time(at, &self.samples);
        seek(&self.player, &self.seeking, to);
    }
}

fn seek(player: &Retained<AVPlayer>, seeking: &Rc<Seeking>, to: CMTime) {
    unsafe {
        // Not loaded yet: such a seek has no answer.
        if player.status() != AVPlayerStatus::ReadyToPlay {
            return player.seekToTime_toleranceBefore_toleranceAfter(to, kCMTimeZero, kCMTimeZero);
        }
        if seeking.busy.replace(true) {
            return seeking.next.set(Some(to));
        }
        let mtm = MainThreadMarker::new().expect("main thread");
        let both = Arc::new(MainThreadBound::new((player.clone(), seeking.clone()), mtm));
        let done = RcBlock::new(move |_: Bool| {
            let both = both.clone();
            DispatchQueue::main().exec_async(move || {
                let (player, seeking) = both.get(MainThreadMarker::new().unwrap());
                seeking.busy.set(false);
                if let Some(next) = seeking.next.take() {
                    seek(player, seeking, next);
                }
            });
        });
        player.seekToTime_toleranceBefore_toleranceAfter_completionHandler(
            to,
            kCMTimeZero,
            kCMTimeZero,
            &done,
        );
    }
}

impl trim::Media for Media {
    fn seek(&mut self, at: u64) {
        match self {
            Self::Video(video) => video.seek(at),
            Self::Gif(gif) => gif.seek(at),
        }
    }

    fn play(&mut self, range: Range, at: u64) {
        self.seek(at);
        match self {
            Self::Video(Video {
                player, samples, ..
            }) => unsafe {
                if let Some(item) = player.currentItem() {
                    item.setForwardPlaybackEndTime(video::seek_time(range.end, samples));
                }
                player.play();
            },
            Self::Gif(gif) => gif.play(range, at),
        }
    }

    fn pause(&mut self) {
        match self {
            Self::Video(video) => unsafe { video.player.pause() },
            Self::Gif(gif) => gif.pause(),
        }
    }

    fn cover(&mut self, by: Option<(Rect, f64)>) {
        if let Self::Video(Video {
            view: Some(view), ..
        }) = self
        {
            view.leave_out(by);
        }
    }

    fn tick(&mut self) -> Option<u64> {
        match self {
            Self::Video(video) => Some(video::nanos(unsafe { video.player.currentTime() })),
            Self::Gif(gif) => gif.tick(),
        }
    }
}
