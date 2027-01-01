//! The encode/write worker: the only writer of the history. The shell runs it on a thread.

#[cfg(test)]
pub(crate) mod tests;

use std::collections::HashMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use std::{fs, io};

use super::{History, Hold, Item, UploadItem, now};
use crate::brand::NAME;
use crate::canvas::{Canvas, Image};
use crate::document::{Document, Source, cut};
use crate::editor::trim::{Opened as Film, Range, Stop};
use crate::geometry::{PixelRect, PixelSize};
use crate::library::Thumbnail;
use crate::upload::Save;
use crate::upload::Upload;

/// What the writer asks of the system. `scale`: pixels per point.
pub trait Shell: Clone + Send + 'static {
    type Claim: Send;
    /// What it needs to play and cut an MP4.
    type Movie: Clone + Send + 'static;

    fn decode(&self, file: &[u8]) -> io::Result<(Image, f64)>;
    /// Inside `size`. On any thread.
    fn thumbnail(file: &Path, size: PixelSize) -> Thumbnail;
    fn encode(&self, image: &Image, scale: f64) -> Option<Vec<u8>>;
    /// Pixels to a point in the output of a picture of `size` with `scale`.
    fn density(&self, _: &Document, _size: PixelSize, scale: f64) -> f64 {
        scale
    }
    /// The contents of a small JPEG file. On any thread.
    fn jpeg(image: &Image) -> Option<Vec<u8>>;
    fn render(&self, size: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Option<Image>;
    /// `png` is `image` encoded. `None`: not encoded for the clipboard; a refused copy is told to
    /// the user here.
    fn copy(
        &self,
        claim: Self::Claim,
        image: &Image,
        scale: f64,
        png: Arc<Vec<u8>>,
        change: Change,
    ) -> Option<()>;
    fn recover(&self, recording: &Path) -> io::Result<PixelSize>;
    fn open_recording(&self, item: Item, hold: Hold) -> io::Result<Film<Self::Movie>>;
    /// Writes `range` of `recording`, an MP4, to `to`.
    fn cut(
        recording: &Film<Self::Movie>,
        movie: &Self::Movie,
        to: &Path,
        range: Range,
        stop: &Stop,
    ) -> io::Result<()>;
    fn local_time(&self) -> String;
    /// On the thread of the writer.
    fn trash(path: &Path) -> io::Result<()>;
    /// Runs `act` on the main thread, after what was posted or copied before.
    fn post(&self, act: impl FnOnce() + Send + 'static);
    fn fail(&self, what: &'static str, why: String);
    /// What `Captures::busy` answers may be another now.
    fn activity() {}
}

/// Bytes of each capture here; `None`: not counted yet. Locked while the disk is asked.
static SIZES: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

pub fn local_bytes() -> Option<u64> {
    Some(SIZES.try_lock().ok()?.as_ref()?.values().sum())
}

/// Looks only at the files of new items and of `changed`. Before the main thread hears of the change.
pub(crate) fn weigh(history: &History, changed: Option<u64>) {
    let Ok(mut sizes) = SIZES.lock() else {
        return;
    };
    let old = sizes.take().unwrap_or_default();
    let size = |item: &Item| {
        let id = item.meta.created_at;
        let known = old.get(&id).filter(|_| changed != Some(id)).copied();
        let count = || {
            let (shown, undo) = item.bytes();
            shown + undo
        };
        (id, known.unwrap_or_else(count))
    };
    *sizes = Some(history.items().iter().map(size).collect());
}

/// Tells of it once what is happening now has ended.
pub fn changed(shell: &impl Shell) {
    fn told<S: Shell>(_: &S) -> fn() {
        S::activity
    }
    shell.post(told(shell));
}

/// The count of the clipboard after a copy, once it is there.
pub type Change = Arc<OnceLock<isize>>;

/// `area` of `frame` with `document` on it goes to the clipboard, then to the history.
pub struct Capture<S: Shell> {
    pub frame: Image,
    pub area: PixelRect,
    /// Of the display.
    pub scale: f64,
    pub points: Option<PixelSize>,
    /// In pixels of `area`.
    pub document: Document,
    pub copy: Option<S::Claim>,
    pub hand_out: bool,
    pub stored: Captured,
}

/// Gets the count of the clipboard after the copy.
type Captured = Box<dyn FnOnce(Opened, HandedOut, Option<isize>) + Send>;

/// The file of it for other applications, when `hand_out` asked for it.
pub type HandedOut = Option<(PathBuf, Hold)>;

pub struct Edit<S: Shell> {
    pub id: u64,
    pub original: Image,
    pub scale: f64,
    pub document: Document,
    pub copy: Option<S::Claim>,
    pub copied: Change,
    pub hand_out: bool,
    pub stored: Stored,
}

/// The item and what was asked for, or why it was not kept.
pub type Stored = Box<dyn FnOnce(std::result::Result<(Item, HandedOut), &'static str>) + Send>;

pub enum Found<S: Shell> {
    Nothing,
    Open(u64),
    Closed(Box<Opened>),
    Recording(u64, Box<Recording<S>>),
}

pub struct Opened {
    pub item: Item,
    pub hold: Hold,
    /// Without the document of the item.
    pub original: Image,
    /// Pixels per point.
    pub scale: f64,
}

/// A finished recording, already in its place in the history.
pub struct Recorded<S: Shell> {
    pub created_at: u64,
    pub file: PathBuf,
    pub size: PixelSize,
    pub stored: Kept<S>,
    /// On the main thread after `stored`, and also without it.
    pub settled: fn(),
}

/// The first picture of a recording fits into it.
const FIRST: PixelSize = PixelSize {
    width: 1920,
    height: 1200,
};

pub type Recording<S> = Film<<S as Shell>::Movie>;
/// For the window of a recording; the first picture is there before the player.
pub type Shown<S> = (Recording<S>, Option<Image>);

/// Gets the item, and the film unless that cannot be read.
pub type Kept<S> = Box<dyn FnOnce(Item, HandedOut, Option<Shown<S>>) + Send>;

pub struct Trim {
    pub id: u64,
    pub range: Option<Range>,
    /// `None`: `range` is the whole recording or already stored.
    pub export: io::Result<Option<Export>>,
    pub hand_out: bool,
    pub hold: Hold,
    pub stored: Stored,
}

pub struct Export(pub PathBuf);

impl Drop for Export {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// What to show an item with that has no window yet.
pub enum Showing<S: Shell> {
    Recording(Box<Recording<S>>),
    Window(Box<Opened>),
}

type ToUpload<S> = (UploadItem, Option<Showing<S>>);
/// `None`: there is nothing to upload.
type FoundUpload<S> = Box<dyn FnOnce(io::Result<Option<ToUpload<S>>>) + Send>;
type LibraryOrder = Box<dyn FnOnce(&mut io::Result<History>) + Send>;

pub enum Order<S: Shell> {
    Capture(Capture<S>),
    Edit(Edit<S>),
    /// The item created at this time, else the latest item.
    Open {
        id: Option<u64>,
        open: Vec<u64>,
        found: Box<dyn FnOnce(Found<S>) + Send>,
    },
    /// As `Open`; `shown`: its window is known to be open.
    UploadItem {
        id: u64,
        shown: bool,
        found: FoundUpload<S>,
    },
    SaveUpload(Save, Sender<io::Result<bool>>),
    /// Answers when everything before it is written; `false`: something since the last `Flush` was
    /// not.
    Flush(Sender<bool>),
    Recorded(Recorded<S>),
    Trim(Trim),
    Rename {
        id: u64,
        name: String,
        stored: Stored,
    },
    Retention(u16),
    Library(LibraryOrder),
    /// `None`: every link stays.
    Delete(Vec<u64>, Option<Mine>, Deleted),
}

/// Of the links that go with an item.
pub type Mine = Box<dyn Fn(&Upload) -> bool + Send>;

/// Gets the links of the items that are gone.
type Deleted = Box<dyn FnOnce(io::Result<()>, Vec<Upload>) + Send>;

/// Whether everything ordered so far was written; `None`: not known in time. A failure since the
/// last call counts even when it was shown: one still in the queue looks the same.
pub fn drain<S: Shell>(orders: &Sender<Order<S>>, limit: Duration) -> Option<bool> {
    let (done, finished) = mpsc::channel();
    let sent = orders.send(Order::Flush(done));
    match finished.recv_timeout(limit) {
        Ok(kept) => Some(kept),
        Err(RecvTimeoutError::Timeout) if sent.is_ok() => None,
        // The writer is gone and will save nothing more: holding the process back helps nobody.
        Err(_) => Some(true),
    }
}

pub(crate) const RENAME_FAILED: &str = "Rename failed";
const NOT_ENCODED: &str = "The image could not be encoded: nothing was copied or saved.";

/// The output of `document` over the capture in `file`, with its scale.
fn painted(shell: &impl Shell, file: &Path, document: &Document) -> io::Result<(Image, f64)> {
    let (original, scale) = shell.decode(&fs::read(file)?)?;
    let scale = shell.density(document, original.size, scale);
    let image = draw(shell, original, document).ok_or(io::ErrorKind::InvalidData)?;
    Ok((image, scale))
}

/// Inside `size`: a small picture from the capture in `file`, never of what `document` hides.
pub(crate) fn small(
    shell: &impl Shell,
    file: &Path,
    document: &Document,
    size: PixelSize,
) -> Option<Image> {
    let (image, _) = painted(shell, file, document).ok()?;
    let fit = |to: u32, from: u32| f64::from(to) / f64::from(from);
    let zoom = fit(size.width, image.size.width).min(fit(size.height, image.size.height));
    let side = |length: u32| (f64::from(length) * zoom.min(1.0)).round().max(1.0) as u32;
    let small = Document {
        output_size: Some(PixelSize {
            width: side(image.size.width),
            height: side(image.size.height),
        }),
        ..Document::default()
    };
    draw(shell, image, &small)
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub struct Writer<S: Shell> {
    shell: S,
    history: io::Result<History>,
    kept: bool,
}

impl<S: Shell> Writer<S> {
    pub fn open(shell: S, root: PathBuf, retention_days: u16) -> Self {
        let painter = shell.clone();
        let render = Box::new(move |original: &Path, document: &Document| {
            let (image, scale) = painted(&painter, original, document)?;
            let contents = painter.encode(&image, scale);
            contents.ok_or_else(|| io::ErrorKind::InvalidData.into())
        });
        let recover = |file: &Path| shell.recover(file);
        let history = History::open(root, now(), retention_days, S::trash, render, recover);
        let writer = Self {
            shell,
            history,
            kept: true,
        };
        writer.weigh(None);
        writer
    }

    fn weigh(&self, changed: Option<u64>) {
        if let Ok(history) = &self.history {
            weigh(history, changed);
        }
    }

    pub fn run(&mut self, order: Order<S>) {
        match order {
            Order::Capture(capture) => {
                if let Err(error) = self.store(capture) {
                    self.lost("Could not save the capture to the Library.", error);
                    // Nobody answers, and an upload asked for with it is not to come.
                    changed(&self.shell);
                }
            }
            Order::Edit(edit) => {
                let (result, stored) = self.store_edit(edit);
                self.answer(result, stored, "Could not save the edits.");
            }
            Order::Open { id, open, found } => match self.find(id, &open) {
                Ok(item) => self.shell.post(move || found(item)),
                Err(error) => self
                    .shell
                    .fail("Could not open the capture.", error.to_string()),
            },
            Order::UploadItem { id, shown, found } => {
                let item = self.upload_item(id, shown);
                self.shell.post(move || found(item));
            }
            Order::SaveUpload(save, done) => {
                let saved = self.history().and_then(|history| history.save_upload(save));
                let _ = done.send(saved);
            }
            Order::Flush(done) => {
                let _ = done.send(std::mem::replace(&mut self.kept, true));
            }
            Order::Recorded(recorded) => {
                let settled = recorded.settled;
                if let Err(error) = self.adopt(recorded) {
                    let why = format!("{error}\n{NAME} will try again next time it starts.");
                    self.lost("Could not add the recording to the Library.", why.into());
                }
                self.shell.post(settled);
            }
            // Deleted during the export: nothing is lost.
            Order::Trim(trim) if self.is_deleted(trim.id) => {
                self.shell
                    .post(move || (trim.stored)(Err("The recording was deleted.")));
            }
            Order::Trim(trim) => {
                let (result, stored) = self.trim(trim);
                self.answer(result, stored, "Could not save the trim.");
            }
            Order::Rename { id, name, stored } => {
                let history = self.history();
                let renamed = history.and_then(|all| all.rename(id, &name).cloned());
                self.kept &= renamed.is_ok();
                let renamed = renamed.map(|item| (item, None));
                let renamed = renamed.map_err(|_| RENAME_FAILED);
                self.shell.post(move || stored(renamed));
            }
            Order::Retention(days) => {
                if let Ok(history) = &mut self.history {
                    history.set_retention(days, now());
                }
                self.weigh(None);
            }
            Order::Library(act) => act(&mut self.history),
            Order::Delete(ids, mine, done) => {
                let mine = mine.unwrap_or_else(|| Box::new(|_| false));
                let (mut result, mut links) = (Ok(()), Vec::new());
                for id in ids {
                    match self.history().and_then(|all| all.delete_with(id, &*mine)) {
                        Ok(gone) => links.extend(gone),
                        Err(error) => result = Err(error),
                    }
                }
                self.weigh(None);
                self.shell.post(move || done(result, links));
            }
        }
    }

    fn is_deleted(&self, id: u64) -> bool {
        let history = self.history.as_ref();
        history.is_ok_and(|history| history.find(id).is_none())
    }

    fn lost(&mut self, what: &'static str, error: Box<dyn Error>) {
        self.kept = false;
        self.shell.fail(what, error.to_string());
    }

    fn answer(&mut self, result: Result<(Item, HandedOut)>, stored: Stored, what: &'static str) {
        self.kept &= result.is_ok();
        if let Ok((item, _)) = &result {
            self.weigh(Some(item.meta.created_at));
        }
        let result = result.map_err(|error| {
            let kind = error.downcast_ref::<io::Error>().map(io::Error::kind);
            match kind {
                Some(io::ErrorKind::StorageFull) => "Not saved: the disk is full.",
                _ => what,
            }
        });
        self.shell.post(move || stored(result));
    }

    pub(crate) fn history(&mut self) -> io::Result<&mut History> {
        let history = self.history.as_mut();
        history.map_err(|error| io::Error::other(error.to_string()))
    }

    fn store(&mut self, capture: Capture<S>) -> Result<()> {
        let Capture {
            frame,
            area,
            mut scale,
            points,
            mut document,
            copy,
            hand_out,
            stored,
        } = capture;
        let mut original = cut(&frame, area);
        drop(frame);
        if let Some(points) = points {
            document.rebase_capture(original.size, points);
            let shrink = Document {
                output_size: Some(points),
                ..Document::default()
            };
            original = draw(&self.shell, original, &shrink).ok_or(NOT_ENCODED)?;
            document.output_size.take_if(|output| *output == points);
            scale = 1.0;
        }
        let size = original.size;
        let edited = document != Document::default();
        let image = if edited {
            draw(&self.shell, original.clone(), &document).ok_or(NOT_ENCODED)?
        } else {
            original.clone()
        };
        let change = Change::default();
        let density = self.shell.density(&document, original.size, scale);
        let output = self.encode(&image, density, copy, change.clone())?;
        let name = format!("{}.png", self.shell.local_time());
        if edited {
            let original = self.shell.encode(&original, scale).ok_or(NOT_ENCODED)?;
            let history = self.history()?;
            history.add_edited(now(), &name, size, &original, document, &output)
        } else {
            self.history()?.add(now(), &name, size, &output)
        }?;
        let history = self.history()?;
        let item = history.items().last().expect("just added").clone();
        let hold = history.hold(item.meta.created_at);
        let file = hand_out.then(|| item.hand_out()).flatten();
        let file = file.map(|file| (file, hold.clone()));
        let opened = Opened {
            item,
            hold,
            original,
            scale,
        };
        self.weigh(None);
        self.shell
            .post(move || stored(opened, file, change.get().copied()));
        Ok(())
    }

    fn adopt(&mut self, recorded: Recorded<S>) -> Result<()> {
        let Recorded {
            created_at,
            file,
            size,
            stored,
            ..
        } = recorded;
        let history = self.history()?;
        let item = history.adopt(created_at, file, size)?.clone();
        let hold = history.hold(created_at);
        let file = Some((item.file.clone(), hold.clone()));
        let recording = self.shell.open_recording(item.clone(), hold);
        let recording = recording.inspect_err(|error| {
            let what = "Could not show the recording. It is in the history.";
            self.shell.fail(what, error.to_string());
        });
        let first = |recording| (recording, S::thumbnail(&item.file, FIRST).image);
        let shown = recording.ok().map(first);
        self.weigh(None);
        self.shell.post(move || stored(item, file, shown));
        Ok(())
    }

    fn store_edit(&mut self, edit: Edit<S>) -> (Result<(Item, HandedOut)>, Stored) {
        let Edit {
            id,
            original,
            scale,
            document,
            copy,
            copied,
            hand_out,
            stored,
        } = edit;
        let store = || {
            let item = if let Some(item) = self.history()?.unchanged(id, &document).cloned() {
                if let Some(claim) = copy {
                    let png = Arc::new(fs::read(item.shown().ok_or(NOT_ENCODED)?)?);
                    let (image, scale) = self.shell.decode(&png).map_err(|_| NOT_ENCODED)?;
                    self.shell
                        .copy(claim, &image, scale, png, copied)
                        .ok_or(NOT_ENCODED)?;
                }
                item
            } else {
                let scale = self.shell.density(&document, original.size, scale);
                let image = draw(&self.shell, original, &document).ok_or(NOT_ENCODED)?;
                let png = self.shell.encode(&image, scale).ok_or(NOT_ENCODED)?;
                let item = self.history()?.edit(id, document, &png)?.clone();
                // Only now: no later save could replace a copy the history does not know.
                if let Some(claim) = copy {
                    self.shell
                        .copy(claim, &image, scale, Arc::new(png), copied)
                        .ok_or(NOT_ENCODED)?;
                }
                item
            };
            let file = hand_out.then(|| item.hand_out()).flatten();
            let history = self.history()?;
            Ok((item, file.map(|file| (file, history.hold(id)))))
        };
        (store(), stored)
    }

    fn trim(&mut self, trim: Trim) -> (Result<(Item, HandedOut)>, Stored) {
        let Trim {
            id,
            range,
            export,
            hand_out,
            hold: _hold,
            stored,
        } = trim;
        let store = || {
            let export = export?;
            let rendered = export.as_ref().map(|file| file.0.as_path());
            let history = self.history()?;
            let item = history.trim(id, range, rendered)?.clone();
            let file = hand_out.then(|| item.hand_out()).flatten();
            Ok((item, file.map(|file| (file, history.hold(id)))))
        };
        (store(), stored)
    }

    fn find(&mut self, id: Option<u64>, editors: &[u64]) -> io::Result<Found<S>> {
        let history = self.history()?;
        let wanted = |item: &&Item| id.is_none_or(|id| item.meta.created_at == id);
        let Some(item) = history.items().iter().rev().find(wanted).cloned() else {
            return Ok(Found::Nothing);
        };
        let id = item.meta.created_at;
        if editors.contains(&id) {
            return Ok(Found::Open(id));
        }
        let hold = history.hold(id);
        if is_recording(&item) {
            let opened = self.shell.open_recording(item, hold)?;
            return Ok(Found::Recording(id, opened.into()));
        }
        let (original, scale) = self.shell.decode(&fs::read(&item.file)?)?;
        Ok(Found::Closed(Box::new(Opened {
            item,
            hold,
            original,
            scale,
        })))
    }

    fn upload_item(&mut self, id: u64, shown: bool) -> io::Result<Option<ToUpload<S>>> {
        let Some(capture) = self.history()?.upload_item(id)? else {
            return Ok(None);
        };
        if shown {
            return Ok(Some((capture, None)));
        }
        let decode = |file: &Path| fs::read(file).and_then(|file| self.shell.decode(&file));
        let (item, hold) = (capture.item.clone(), capture.hold.clone());
        let showing = if is_recording(&item) {
            let opened = self.shell.open_recording(item, hold);
            opened.ok().map(|opened| Showing::Recording(opened.into()))
        } else {
            decode(&item.file).ok().map(|(original, scale)| {
                Showing::Window(Box::new(Opened {
                    item,
                    hold,
                    original,
                    scale,
                }))
            })
        };
        Ok(Some((capture, showing)))
    }

    /// The PNG of an output, already on its way to the clipboard.
    fn encode(
        &self,
        image: &Image,
        scale: f64,
        copy: Option<S::Claim>,
        change: Change,
    ) -> Result<Arc<Vec<u8>>> {
        let png = Arc::new(self.shell.encode(image, scale).ok_or(NOT_ENCODED)?);
        if let Some(claim) = copy {
            self.shell
                .copy(claim, image, scale, png.clone(), change)
                .ok_or(NOT_ENCODED)?;
        }
        Ok(png)
    }
}

/// The output of `document`: nothing else of a capture leaves this file.
fn draw(shell: &impl Shell, original: Image, document: &Document) -> Option<Image> {
    let size = document.output_size(original.size);
    let mut source = Source::new(original);
    shell.render(size, |canvas| document.paint_output(canvas, &mut source))
}

fn is_recording(item: &Item) -> bool {
    item.file.extension().is_some_and(|kind| kind != "png")
}
