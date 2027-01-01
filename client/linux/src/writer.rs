use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread;

use glib::{ControlFlow, Priority};
use papershot_core::canvas::{Canvas, Image};
use papershot_core::editor::trim::{self, Range, Stop};
use papershot_core::geometry::PixelSize;
use papershot_core::history::writer::{self, Change, Shell, Writer};
use papershot_core::history::{Hold, Item};
use papershot_core::library::Thumbnail;

use crate::app;
use crate::exchange::Claim;
use crate::media::{self, Movie};
use crate::{canvas, library};

pub type Order = writer::Order<System>;

/// Everything of the system that core asks for; the state is in the `App` of the main thread.
#[derive(Clone)]
pub struct System;

impl Shell for System {
    type Claim = Claim;
    type Movie = Arc<Movie>;

    fn decode(&self, file: &[u8]) -> io::Result<(Image, f64)> {
        canvas::decode(file)
    }

    fn thumbnail(file: &Path, size: PixelSize) -> Thumbnail {
        library::thumbnail(file, size)
    }

    fn encode(&self, image: &Image, scale: f64) -> Option<Vec<u8>> {
        canvas::png(image, scale).ok()
    }

    fn jpeg(image: &Image) -> Option<Vec<u8>> {
        canvas::jpeg(image).ok()
    }

    fn render(&self, size: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Option<Image> {
        canvas::Drawing::new().ok()?.render(size, paint).ok()
    }

    fn copy(
        &self,
        claim: Claim,
        _: &Image,
        _: f64,
        png: Arc<Vec<u8>>,
        change: Change,
    ) -> Option<()> {
        match claim.image(png) {
            Ok(Some(count)) => {
                let _ = change.set(count);
            }
            Ok(None) => {}
            Err(error) => self.post(move || {
                app::with(|app| app.captures.copy_refused(error.to_string()));
            }),
        }
        Some(())
    }

    fn recover(&self, recording: &Path) -> io::Result<PixelSize> {
        media::whole(recording)
    }

    fn open_recording(&self, item: Item, hold: Hold) -> io::Result<trim::Opened<Arc<Movie>>> {
        trim::Opened::read(item, hold, media::index)
    }

    fn cut(
        recording: &trim::Opened<Arc<Movie>>,
        movie: &Arc<Movie>,
        to: &Path,
        range: Range,
        stop: &Stop,
    ) -> io::Result<()> {
        media::trim(&recording.item.file, to, range, movie, stop)
    }

    fn local_time(&self) -> String {
        let now = glib::DateTime::now_local().and_then(|now| now.format("%Y-%m-%d %H-%M-%S"));
        now.map_or_else(|_| "Capture".into(), Into::into)
    }

    fn trash(path: &Path) -> io::Result<()> {
        library::trash(path)
    }

    fn post(&self, act: impl FnOnce() + Send + 'static) {
        let mut act = Some(act);
        // Not `invoke`: from the main thread that would run it at once.
        glib::source::idle_add_full(Priority::DEFAULT, move || {
            if let Some(act) = act.take() {
                act();
            }
            ControlFlow::Break
        });
    }

    fn fail(&self, what: &'static str, why: String) {
        self.post(move || app::with(|app| app.tell(what, why)));
    }
}

pub fn start(system: System, root: PathBuf, retention_days: u16) -> Sender<Order> {
    let (sender, orders) = channel();
    thread::spawn(move || {
        let mut writer = Writer::open(system, root, retention_days);
        for order in orders {
            writer.run(order);
        }
    });
    sender
}
