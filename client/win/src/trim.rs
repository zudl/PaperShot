use std::cell::{Cell, OnceCell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use papershot_core::canvas::Image;
use papershot_core::ear::Ear;
use papershot_core::editor::trim::{
    self, Command, Media as _, Range, SECOND, Stop, Store, THUMB, Trim,
};
use papershot_core::geometry::{PixelSize, Rect, Size};
use papershot_core::gif::{self, Player};
use papershot_core::history::writer::Shell as _;
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::surface::{Effect, Window as _};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, HMONITOR, MapWindowPoints,
    RGN_DIFF, SetWindowRgn,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::SystemServices::SS_BLACKRECT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{
    DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BSTR, Interface, Result, implement, w};

use crate::app::with;
use crate::host::{self, Host, Kind};
use crate::recorder::file::{self, Movie};
use crate::recorder::has_output;
use crate::writer::System;
use crate::{canvas, ear, editor};

pub(crate) type Opened = trim::Opened<Arc<Movie>>;

/// `quietly`: without the keyboard. Of the commands `store` takes the saves.
pub(crate) fn open(
    monitor: HMONITOR,
    quietly: bool,
    system: System,
    opened: Opened,
    keys: Rc<Keymap>,
    (store, command): (
        impl Fn(&Opened, Store) + 'static,
        impl Fn(&Host<Trim>, Command) + 'static,
    ),
    closed: impl Fn() + 'static,
) -> Result<Host<Trim>> {
    let id = opened.item.meta.created_at;
    let size = opened.item.meta.size;
    let title = opened.item.name();
    let surface = Trim::new(
        Platform::Windows,
        keys,
        opened.timeline.clone(),
        opened.item.clone(),
    );
    let initial = surface.current();
    let fit = |scale, room| Trim::window_size(size, scale, room);
    let media = Rc::new(RefCell::new(None::<Media>));
    let stop = Stop::default();
    let tab: Rc<OnceCell<Host<Ear>>> = Rc::default();
    let command = {
        let (media, opened, tab) = (media.clone(), opened.clone(), tab.clone());
        move |host: &Host<Trim>, asked| match trim::run(host, &media, asked) {
            Some(Command::Store(asked)) => store(&opened, asked),
            Some(Command::Drag(file)) => {
                if let Some(tab) = tab.get() {
                    tab.update(|ear| ear.drag(file));
                }
            }
            Some(asked) => command(host, asked),
            None => {}
        }
    };
    let host = Host::open(
        Kind::Capture {
            title: &title,
            smallest: Trim::SMALLEST,
            quiet: quietly,
        },
        editor::placed(monitor, fit)?,
        surface,
        command,
        {
            let stop = stop.clone();
            move || {
                stop.ask();
                closed();
            }
        },
    )?;
    let window = host.window().ok_or_else(windows::core::Error::empty)?;
    let load = {
        let (system, opened, host) = (system.clone(), opened.clone(), host.clone());
        let stop = stop.clone();
        move || {
            let mut path = PathBuf::new();
            host.update(|surface| {
                path = surface.file();
                Vec::new()
            });
            if opened.movie.is_some() {
                return Video::open(window, &path, size, system.clone(), id).map(Media::Video);
            }
            let system = system.clone();
            let stop = stop.clone();
            let show = move |picture: io::Result<_>| {
                if stop.is_asked() {
                    return;
                }
                let stop = stop.clone();
                system.post(move || {
                    if !stop.is_asked() {
                        match picture {
                            Ok(picture) => update(id, |surface| surface.picture(picture)),
                            Err(error) => with(|app| {
                                app.tell("Could not preview the recording.", error.to_string())
                            }),
                        }
                    }
                });
            };
            let (timeline, hold) = (opened.timeline.clone(), opened.hold.clone());
            let player = Player::start(path, timeline, hold, show)?;
            Ok(Media::Gif(player))
        }
    };
    let mut player = load().inspect_err(|_| host.close())?;
    player.seek(initial);
    media.replace(Some(player));
    let_go(window, &media, load, system.clone(), id)?;
    let (trim, text) = (host.clone(), host::shared_drawing()?);
    let attached = ear::attach(&host, move |asked| {
        trim.update(|trim| trim.pull(asked, &*text));
    })?;
    if let Some(attached) = attached {
        let _ = tab.set(attached);
    }
    show_strip(system, opened, id, stop)?;
    if !quietly {
        host.show();
    }
    Ok(host)
}

type Shown = Box<dyn Fn(bool)>;

/// The file is open only while the window is to be seen: Windows does not move the folder of an
/// open file to the Recycle Bin.
fn let_go(
    window: HWND,
    media: &Rc<RefCell<Option<Media>>>,
    load: impl Fn() -> Result<Media> + 'static,
    system: System,
    id: u64,
) -> Result<()> {
    let (media, cover) = (Rc::downgrade(media), Cell::new(None));
    let shown: Shown = Box::new(move |shown| {
        let Some(media) = media.upgrade() else {
            return;
        };
        if !shown {
            let gone = media.take();
            if let Some(Media::Video(video)) = &gone {
                cover.set(video.cover.get());
            }
        } else if media.borrow().is_none() {
            match load() {
                Ok(mut player) => {
                    player.cover(cover.take());
                    media.replace(Some(player));
                    system.post(move || {
                        update(id, |surface| {
                            vec![Effect::Command(Command::Seek(surface.current()))]
                        });
                    });
                }
                Err(error) => system.fail("Could not preview the recording.", error.to_string()),
            }
        }
    });
    let shown = Box::into_raw(Box::new(shown));
    unsafe { SetWindowSubclass(window, Some(watch), 0, shown as usize) }.ok()
}

unsafe extern "system" fn watch(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    shown: usize,
) -> LRESULT {
    unsafe {
        let result = DefSubclassProc(window, message, wparam, lparam);
        match message {
            // 0: by `ShowWindow`, not with its owner.
            WM_SHOWWINDOW if lparam.0 == 0 => (*(shown as *const Shown))(wparam.0 != 0),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(window, Some(watch), id);
                drop(Box::from_raw(shown as *mut Shown));
            }
            _ => {}
        }
        result
    }
}

/// Without them the strip stays empty, and still cuts.
fn show_strip(system: System, opened: Opened, id: u64, stop: Stop) -> Result<()> {
    let work = move || {
        if stop.is_asked() {
            return;
        }
        let Ok(_thread) = host::UiThread::new() else {
            return;
        };
        let path = &opened.item.file;
        let shrink = |image: &Image| canvas::shrink(image, THUMB).ok();
        let strip = match &opened.movie {
            Some(movie) => file::strip(path, &opened.timeline, movie, &stop, shrink),
            None => gif::strip(path, &opened.timeline, Some(&stop), shrink),
        };
        if !stop.is_asked() {
            let strip = strip.unwrap_or_default();
            system.post(move || {
                if !stop.is_asked() {
                    update(id, |surface| surface.show_strip(strip));
                }
            });
        }
    };
    thread::Builder::new().name("strip".into()).spawn(work)?;
    Ok(())
}

fn update(id: u64, change: impl FnOnce(&mut Trim) -> Vec<Effect<Command>>) {
    with(|app| {
        if let Some(window) = app.captures.trimmers.get(id) {
            window.update(change);
        }
    });
}

enum Media {
    Video(Video),
    Gif(Player),
}

impl trim::Media for Media {
    fn seek(&mut self, at: u64) {
        match self {
            Self::Video(video) => video.seek(at),
            Self::Gif(gif) => gif.seek(at),
        }
    }

    fn play(&mut self, range: Range, at: u64) {
        match self {
            Self::Video(video) => {
                video.seek(at);
                video.end = range.end;
                let _ = unsafe { video.engine.Play() };
            }
            Self::Gif(gif) => gif.play(range, at),
        }
    }

    fn pause(&mut self) {
        match self {
            Self::Video(video) => {
                let _ = unsafe { video.engine.Pause() };
                if video.at() >= video.end {
                    // The pictures after the cut are not part of it.
                    video.seek(video.end.saturating_sub(2 * INTO_FRAME));
                }
            }
            Self::Gif(gif) => gif.pause(),
        }
    }

    fn cover(&mut self, by: Option<(Rect, f64)>) {
        if let Self::Video(video) = self {
            video.cover.set(by);
            leave_out(video.view, by);
        }
    }

    fn tick(&mut self) -> Option<u64> {
        match self {
            Self::Video(video) => Some(video.at()),
            Self::Gif(gif) => gif.tick(),
        }
    }
}

/// The engine takes seconds: exactly at the start of a frame it can round to the one before.
const INTO_FRAME: u64 = SECOND / 1000;

/// What the surface paints over the player, with the radius of its corners.
type Cover = Rc<Cell<Option<(Rect, f64)>>>;

/// Plays an MP4 into a window of its own over the preview.
struct Video {
    engine: IMFMediaEngine,
    parent: HWND,
    view: HWND,
    cover: Cover,
    end: u64,
    _mf: file::MediaFoundation,
}

impl Video {
    fn open(parent: HWND, path: &Path, size: PixelSize, system: System, id: u64) -> Result<Self> {
        unsafe {
            let _mf = file::MediaFoundation::start()?;
            let view = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                None,
                // Shown with its first picture: until then the surface paints one. Disabled, it
                // leaves the pointer to the surface.
                WS_CHILD | WS_DISABLED | WINDOW_STYLE(SS_BLACKRECT.0),
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                None,
                None,
            )?;
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let config = file::attributes(2)?;
            let listener: IMFMediaEngineNotify = Listener {
                system,
                id,
                view: view.0 as isize,
            }
            .into();
            config.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &listener)?;
            config.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, view.0 as u64)?;
            // Without an output the engine plays nothing at all, the pictures neither.
            let mute = if has_output() {
                0
            } else {
                MF_MEDIA_ENGINE_FORCEMUTE.0 as u32
            };
            let engine = factory.CreateInstance(mute, &config)?;
            let cover = Cover::default();
            let video = Self {
                engine,
                parent,
                view,
                cover: cover.clone(),
                end: u64::MAX,
                _mf,
            };
            let engine: IMFMediaEngineEx = video.engine.cast()?;
            engine.SetSourceFromByteStream(&file::stream(path)?, &BSTR::from("recording.mp4"))?;
            let preview = Box::new(Preview {
                view,
                engine,
                size,
                cover,
            });
            preview.fit(parent);
            let preview = Box::into_raw(preview) as usize;
            SetWindowSubclass(parent, Some(follow), 0, preview).ok()?;
            Ok(video)
        }
    }

    fn seek(&self, at: u64) {
        let seconds = (at + INTO_FRAME) as f64 / SECOND as f64;
        // Refused before the file is loaded: `Listener` asks again then.
        let _ = unsafe { self.engine.SetCurrentTime(seconds) };
    }

    fn at(&self) -> u64 {
        unsafe {
            if self.engine.IsEnded().as_bool() {
                return u64::MAX;
            }
            (self.engine.GetCurrentTime() * SECOND as f64) as u64
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
            let mut preview = 0;
            if GetWindowSubclass(self.parent, Some(follow), 0, Some(&mut preview)).as_bool() {
                let _ = RemoveWindowSubclass(self.parent, Some(follow), 0);
                drop(Box::from_raw(preview as *mut Preview));
                let _ = DestroyWindow(self.view);
            }
        }
    }
}

struct Preview {
    view: HWND,
    engine: IMFMediaEngineEx,
    size: PixelSize,
    cover: Cover,
}

impl Preview {
    fn fit(&self, parent: HWND) {
        unsafe {
            let mut area = RECT::default();
            if GetClientRect(parent, &mut area).is_err() {
                return;
            }
            let bounds = Size {
                width: area.right.into(),
                height: area.bottom.into(),
            };
            let scale = f64::from(GetDpiForWindow(parent)) / 96.0;
            let screen = Trim::screen(bounds, scale, self.size);
            let size = RECT {
                left: 0,
                top: 0,
                right: screen.width as i32,
                bottom: screen.height as i32,
            };
            let _ = SetWindowPos(
                self.view,
                None,
                screen.x as i32,
                screen.y as i32,
                size.right,
                size.bottom,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let border = MFARGB {
                rgbBlue: 22,
                rgbGreen: 20,
                rgbRed: 20,
                rgbAlpha: 255,
            };
            let _ = self
                .engine
                .UpdateVideoStream(None, Some(&size), Some(&border));
            if self.cover.get().is_some() {
                leave_out(self.view, self.cover.get());
            }
        }
    }
}

/// Cuts it out of the player, which would hide it.
fn leave_out(view: HWND, hole: Option<(Rect, f64)>) {
    unsafe {
        let region = hole.and_then(|(hole, radius)| {
            let (mut area, mut origin) = (RECT::default(), [POINT::default()]);
            GetClientRect(view, &mut area).ok()?;
            MapWindowPoints(Some(view), GetParent(view).ok(), &mut origin);
            let (x, y) = (hole.x as i32 - origin[0].x, hole.y as i32 - origin[0].y);
            // Its right and bottom edges are left out of a region.
            let (right, bottom) = (x + hole.width as i32 + 1, y + hole.height as i32 + 1);
            let round = 2 * radius as i32;
            let all = CreateRectRgn(0, 0, area.right, area.bottom);
            let hole = CreateRoundRectRgn(x, y, right, bottom, round, round);
            CombineRgn(Some(all), Some(all), Some(hole), RGN_DIFF);
            let _ = DeleteObject(hole.into());
            Some(all)
        });
        // The system owns the region afterwards.
        SetWindowRgn(view, region, true);
    }
}

unsafe extern "system" fn follow(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    preview: usize,
) -> LRESULT {
    unsafe {
        let result = DefSubclassProc(window, message, wparam, lparam);
        match message {
            WM_SIZE => (*(preview as *const Preview)).fit(window),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(window, Some(follow), id);
                drop(Box::from_raw(preview as *mut Preview));
            }
            _ => {}
        }
        result
    }
}

#[implement(IMFMediaEngineNotify)]
struct Listener {
    system: System,
    id: u64,
    /// `HWND`.
    view: isize,
}

impl IMFMediaEngineNotify_Impl for Listener_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        let id = self.id;
        match MF_MEDIA_ENGINE_EVENT(event as i32) {
            MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA => self.system.post(move || {
                update(id, |surface| {
                    vec![Effect::Command(Command::Seek(surface.current()))]
                });
            }),
            MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY => {
                let view = self.view;
                self.system.post(move || {
                    let _ = unsafe { ShowWindow(HWND(view as _), SW_SHOWNOACTIVATE) };
                });
            }
            MF_MEDIA_ENGINE_EVENT_ERROR => self.system.fail(
                "Could not preview the recording.",
                "Trimming still works.".into(),
            ),
            _ => {}
        }
        Ok(())
    }
}
