use std::cell::{OnceCell, RefCell};
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use papershot_core::canvas::Image;
use papershot_core::ear::Ear;
use papershot_core::editor::trim::{self, Command, Media as _, Range, Store, THUMB, Trim};
use papershot_core::geometry::{PixelSize, Rect};
use papershot_core::gif;
use papershot_core::history::writer::Shell as _;
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::surface::{Effect, Window as _};

use crate::app::with;
use crate::editor::{logical_room, placed};
use crate::host::{self, Host, Kind, Monitor};
use crate::media::{self, Movie, Player};
use crate::writer::System;
use crate::{canvas, ear};

pub type Opened = trim::Opened<Arc<Movie>>;

/// `quietly`: without the keyboard. Of the commands `store` takes the saves.
pub fn open(
    monitor: Monitor,
    quietly: bool,
    opened: Opened,
    keys: Rc<Keymap>,
    store: impl Fn(&Opened, Store) + 'static,
    command: impl Fn(&Host<Trim>, Command) + 'static,
    closed: impl Fn() + 'static,
) -> io::Result<Host<Trim>> {
    let path = opened.item.source();
    let id = opened.item.meta.created_at;
    let size = opened.item.meta.size;
    let title = path.file_stem().unwrap_or_default().to_string_lossy();
    let (timeline, item) = (opened.timeline.clone(), opened.item.clone());
    let surface = Trim::new(Platform::Linux, keys, timeline, item);
    let initial = surface.current();
    let playing = Rc::new(RefCell::new(None::<Media>));
    let tab: Rc<OnceCell<Host<Ear>>> = Rc::default();
    let command = {
        let (media, opened, tab) = (playing.clone(), opened.clone(), tab.clone());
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
    let kind = Kind::Capture {
        title: &title,
        smallest: Trim::SMALLEST,
        quiet: quietly,
    };
    let bounds = Trim::window_size(size, monitor.scale, logical_room(monitor));
    let host = Host::open(kind, placed(monitor, bounds), surface, command, closed)?;
    let player = if opened.movie.is_some() {
        let shown = move |picture| show(id, picture);
        // More pixels than the monitor has would only be thrown away.
        let most = PixelSize {
            width: monitor.bounds.width.min(size.width),
            height: monitor.bounds.height.min(size.height),
        };
        Player::open(&path, most, shown).map(Media::Video)
    } else {
        let shown = move |picture| System.post(move || show(id, picture));
        let (timeline, hold) = (opened.timeline.clone(), opened.hold.clone());
        gif::Player::start(path, timeline, hold, shown).map(Media::Gif)
    };
    let mut player = player.inspect_err(|_| host.close())?;
    player.seek(initial);
    playing.replace(Some(player));
    let (trim, text) = (host.clone(), host::shared_drawing()?);
    let attached = ear::attach(&host, move |asked| {
        trim.update(|trim| trim.pull(asked, &*text));
    })?;
    let _ = tab.set(attached);
    show_strip(opened, id)?;
    if !quietly {
        host.show();
    }
    Ok(host)
}

fn show(id: u64, picture: io::Result<Image>) {
    match picture {
        Ok(picture) => update(id, |surface| surface.picture(picture)),
        Err(error) => System.fail("Could not preview the recording.", error.to_string()),
    }
}

/// Without them the strip stays empty, and still cuts.
fn show_strip(opened: Opened, id: u64) -> io::Result<()> {
    let work = move || {
        let path = opened.item.source();
        let shrink = |image: &Image| canvas::shrink(image, THUMB).ok();
        let strip = match &opened.movie {
            Some(_) => media::strip(&path, &opened.timeline),
            None => gif::strip(&path, &opened.timeline, shrink),
        };
        let strip = strip.unwrap_or_default();
        System.post(move || update(id, |surface| surface.show_strip(strip)));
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
    Video(Player),
    Gif(gif::Player),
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
            Self::Video(video) => video.play(range, at),
            Self::Gif(gif) => gif.play(range, at),
        }
    }

    fn pause(&mut self) {
        match self {
            Self::Video(video) => video.pause(),
            Self::Gif(gif) => gif.pause(),
        }
    }

    fn cover(&mut self, by: Option<(Rect, f64)>) {
        if let Self::Video(video) = self {
            video.cover(by);
        }
    }

    fn tick(&mut self) -> Option<u64> {
        match self {
            Self::Video(video) => video.tick(),
            Self::Gif(gif) => gif.tick(),
        }
    }
}
