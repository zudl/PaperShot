use std::any::Any;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io;
use std::path::{Path as FilePath, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SendError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{NOTICE, Output, STORE_AFTER};
use crate::canvas::{Canvas, Color, Image, Path, Sampling, Stroke, TextMeasure};
use crate::ear;
use crate::event::{Button as Pointer, Event, Key, Modifiers, View};
use crate::geometry::{PixelSize, Point, Rect, Size};
use crate::gif;
use crate::history::writer::{self, Export, Order, Shell, Stored};
use crate::history::{Hold, Item, Label, Revision};
use crate::keymap::{Keymap, Platform, Scope};
use crate::surface::{Cursor, Effect, Surface, Window};
use crate::title::{Clicked, Offer, Title};
use crate::toolbar::icon;
use crate::upload::{Status, Upload};
use crate::widgets::{Button, Face, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    #[serde(rename = "startNs")]
    pub start: u64,
    #[serde(rename = "endNs")]
    pub end: u64,
}

pub const SECOND: u64 = 1_000_000_000;

#[derive(Clone)]
pub struct Timeline(Vec<u64>);

impl Timeline {
    pub fn new(boundaries: Vec<u64>) -> io::Result<Self> {
        if boundaries.len() < 2 || !boundaries.windows(2).all(|pair| pair[0] < pair[1]) {
            return Err(io::Error::other("The recording has no usable frame times."));
        }
        Ok(Self(boundaries))
    }

    pub fn frame_at(&self, time: u64) -> usize {
        self.0
            .partition_point(|&at| at <= time)
            .saturating_sub(1)
            .min(self.0.len() - 2)
    }

    fn nearest(&self, time: u64) -> usize {
        let frame = self.frame_at(time);
        frame
            + usize::from(
                time.saturating_sub(self.0[frame])
                    >= (self.0[frame + 1] - self.0[frame]).div_ceil(2),
            )
    }

    pub fn thumbs(&self) -> impl Iterator<Item = u64> + use<> {
        let Range { start, end } = self.range();
        let part = (end - start) / (2 * THUMBS as u64);
        let times = (0..THUMBS as u64).map(move |index| start + part * (2 * index + 1));
        let frames: Vec<_> = times.map(|time| self.0[self.frame_at(time)]).collect();
        frames.into_iter()
    }

    pub fn range(&self) -> Range {
        Range {
            start: self.0[0],
            end: self.0[self.0.len() - 1],
        }
    }
}

/// A recording to trim. `M`: what the shell needs to play and cut an MP4.
#[derive(Clone)]
pub struct Opened<M> {
    pub item: Item,
    pub hold: Hold,
    pub timeline: Timeline,
    /// `None`: a GIF.
    pub movie: Option<M>,
}

impl<M> Opened<M> {
    pub fn read(
        item: Item,
        hold: Hold,
        index: impl FnOnce(&FilePath) -> io::Result<(Timeline, M)>,
    ) -> io::Result<Self> {
        let path = item.source();
        let (timeline, movie) = if path.extension().is_some_and(|kind| kind == "gif") {
            (gif::timeline(&path)?, None)
        } else {
            let (timeline, movie) = index(&path)?;
            (timeline, Some(movie))
        };
        Ok(Self {
            item,
            hold,
            timeline,
            movie,
        })
    }
}

/// Clones ask the same work to stop.
#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn ask(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_asked(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl PartialEq for Stop {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What the answer to `Command::Pressed` took at the press of an output: its turn can come after an
/// export. Clones are of the same press.
#[derive(Clone, Debug, Default)]
pub struct Press(Rc<RefCell<Option<Box<dyn Any>>>>);

impl Press {
    pub fn give(&self, taken: impl Any) {
        self.0.replace(Some(Box::new(taken)));
    }

    pub fn take<T: Any>(&self) -> Option<T> {
        let taken = self.0.take()?.downcast().ok()?;
        Some(*taken)
    }
}

impl PartialEq for Press {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Store {
    pub range: Option<Range>,
    /// Else the file of `range` is there already.
    pub changed: bool,
    pub output: Option<Output>,
    pub label: Label,
    pub press: Press,
    pub stop: Stop,
}

/// Threads that write files; quitting waits for them.
#[derive(Default)]
pub struct Exports(RefCell<Vec<Receiver<()>>>);

impl Exports {
    pub fn run(&self, work: impl FnOnce() + Send + 'static) {
        let (done, finished) = mpsc::channel::<()>();
        let mut running = self.0.borrow_mut();
        running.retain(|one| one.try_recv() == Err(TryRecvError::Empty));
        running.push(finished);
        thread::spawn(move || {
            let _done = done;
            work();
        });
    }

    /// `false`: something is not finished in time.
    pub fn wait(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        self.0.borrow().iter().all(|one| {
            let left = deadline.saturating_duration_since(Instant::now());
            one.recv_timeout(left) != Err(RecvTimeoutError::Timeout)
        })
    }

    /// Orders the trim, after its export when the range has changed. `cut` writes that of an MP4.
    pub fn write<S: Shell + Send, M: Clone + Send + 'static>(
        &self,
        shell: S,
        orders: Sender<Order<S>>,
        recording: &Opened<M>,
        store: Store,
        cut: impl FnOnce(&FilePath, &FilePath, Range, &M, &Stop) -> io::Result<()> + Send + 'static,
        stored: Stored,
    ) {
        let Store {
            range,
            output,
            changed,
            label,
            stop,
            ..
        } = store;
        let hand_out = output.is_some_and(Output::hands_out).then_some(label);
        let (id, hold) = (recording.item.meta.created_at, recording.hold.clone());
        let stopped = stop.clone();
        let order = move |export: io::Result<Option<Export>>| {
            if stopped.is_asked() {
                // Before the answer: the next export has the same temporary file.
                drop(export);
                return shell.post(move || stored(Err("The cut has changed.")));
            }
            let trim = writer::Trim {
                id,
                range,
                export,
                hand_out,
                hold,
                stored,
            };
            if let Err(SendError(Order::Trim(trim))) = orders.send(Order::Trim(trim)) {
                shell.post(move || (trim.stored)(Err("Could not save the trim.")));
                shell.fail(
                    "Could not save the trim.",
                    concat!("Restart ", env!("APP_NAME"), ".").into(),
                );
            }
        };
        let Some(range) = range.filter(|_| changed) else {
            return order(Ok(None));
        };
        let (source, movie) = (recording.item.source(), recording.movie.clone());
        let timeline = recording.timeline.clone();
        self.run(move || {
            let export = Export(source.with_file_name(".trim-export.tmp"));
            let written = match &movie {
                Some(movie) => cut(&source, &export.0, range, movie, &stop),
                None => gif::trim(&source, &export.0, range, &timeline, &stop),
            };
            // Windows flushes only a writable handle.
            let file = || File::options().write(true).open(&export.0);
            let synced = written.and_then(|()| file()?.sync_all());
            order(synced.map(|()| Some(export)));
        });
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Seek(u64),
    Play(Range, u64),
    Pause,
    Tick,
    /// Before its `Store`, which can wait for an export.
    Pressed(Output, Press),
    Store(Store),
    /// The cut is another one: what was published is not it.
    Edited,
    Reconnect(Option<isize>),
    Drag(PathBuf),
    /// Out of the way of a drag, or back; also after `Leave`.
    Hide(bool),
    /// Gone for the user, keyboard included; `Close` or `Hide(false)` follows.
    Leave,
    Open(String),
    CopyLink(Revision, Upload),
    /// Answered by `compare_clipboard`.
    CheckLink,
    /// What now lies over the player, with the radius of its corners.
    Cover(Option<(Rect, f64)>),
    Reveal(PathBuf),
    /// Answered by `Trim::renamed`.
    Rename(Label),
    Library,
    /// The capture and its files on the server.
    Delete,
}

pub trait Media {
    fn seek(&mut self, at: u64);
    fn play(&mut self, range: Range, at: u64);
    fn pause(&mut self);
    /// Leaves out what the surface paints over it.
    fn cover(&mut self, by: Option<(Rect, f64)>);
    /// Where it is; `None`: nothing plays.
    fn tick(&mut self) -> Option<u64>;
}

/// Gives back what is not of the player. `media` is empty until the window is open.
pub fn run(
    host: &impl Window<Trim>,
    media: &RefCell<Option<impl Media>>,
    command: Command,
) -> Option<Command> {
    let mut media = media.borrow_mut();
    match (command, media.as_mut()) {
        (Command::Seek(at), Some(media)) => media.seek(at),
        (Command::Play(range, at), Some(media)) => media.play(range, at),
        (Command::Pause, Some(media)) => media.pause(),
        (Command::Cover(by), Some(media)) => media.cover(by),
        (Command::Tick, Some(player)) => {
            let at = player.tick();
            drop(media);
            if let Some(at) = at {
                host.update(|surface| surface.tick(at));
            }
        }
        (
            Command::Seek(_)
            | Command::Play(..)
            | Command::Pause
            | Command::Tick
            | Command::Cover(_),
            None,
        ) => {}
        (other, _) => return Some(other),
    }
    None
}

const TICK: Duration = Duration::from_millis(32);
pub const THUMBS: usize = 12;
pub const THUMB: PixelSize = PixelSize {
    width: 192,
    height: 108,
};
fn bytes(item: &Item) -> u64 {
    fs::metadata(&item.output).map_or(0, |file| file.len())
}

pub fn thumb(size: PixelSize) -> PixelSize {
    let fit = |to: u32, from: u32| f64::from(to) / f64::from(from);
    let zoom = fit(THUMB.width, size.width).min(fit(THUMB.height, size.height));
    let side = |length: u32| (f64::from(length) * zoom.min(1.0)).round().max(1.0) as u32;
    PixelSize {
        width: side(size.width),
        height: side(size.height),
    }
}

const SAVING: Status = Status::Said("Saving…");

/// Logical.
const ROW: f64 = 56.0;
const PADDING: f64 = 10.0;
const GAP: f64 = 10.0;
const STRIP: f64 = 36.0;
const HANDLE: f64 = 9.0;
const REACH: f64 = 5.0;
const BUTTON: f64 = 28.0;
/// A narrower window has no room for the format and the size.
const ROOMY: f64 = 760.0;

#[derive(Clone, Copy, PartialEq)]
enum Grab {
    /// The handle, and how far from its edge it was pressed.
    Handle(usize, f64),
    Head,
    Picture,
}

/// As it was at the moment it was wanted.
struct Wanted {
    range: Option<Range>,
    output: Option<Output>,
    label: Label,
    press: Press,
}

pub struct Trim {
    timeline: Timeline,
    title: Title,
    keys: Rc<Keymap>,
    /// Its file is of `saved` while nothing is `busy`.
    item: Item,
    /// Of the present file.
    bytes: u64,
    handles: [usize; 2],
    undo: Vec<[usize; 2]>,
    redo: Vec<[usize; 2]>,
    grab: Option<Grab>,
    before: [usize; 2],
    at: u64,
    playing: bool,
    saved: Option<Range>,
    /// One export at a time: they share a temporary file.
    busy: Option<Wanted>,
    /// Of `busy`.
    stop: Stop,
    queue: VecDeque<Wanted>,
    /// When a changed cut is stored by itself.
    waiting: Option<Instant>,
    /// A Save As… has its file.
    exporting: bool,
    /// What the clipboard got last, as far as this window knows.
    copied: Option<Range>,
    cursor: Cursor,
    /// When what the window says goes away.
    until: Option<Instant>,
    /// As the player was told.
    cover: Option<(Rect, f64)>,
    pulled: bool,
    /// That of the last press on the tab.
    dragged: Label,
    /// Else the next capture takes the place of the window.
    touched: bool,
    /// The user has closed the window; it goes when the cut is kept.
    closing: bool,
    theme: Theme,
    bounds: Rect,
    bar: Rect,
    play: Button,
    strip: Vec<Image>,
    /// The first picture until the player shows one; of a GIF every one.
    picture: Option<Image>,
}

impl Trim {
    /// Logical: of both rows.
    const ROWS: f64 = Title::HEIGHT + ROW;
    pub const SMALLEST: Size = Size {
        width: 634.0,
        height: Self::ROWS + 150.0,
    };

    /// Logical, on a screen with `room`: the recording fills the window, at its own size if it can.
    pub fn window_size(recording: PixelSize, scale: f64, room: Size) -> Size {
        super::around(recording, scale, room, Self::ROWS, Self::SMALLEST)
    }

    /// The room for the picture in a window of `bounds`, logical.
    pub fn between(bounds: Size) -> Rect {
        let height = (bounds.height - Self::ROWS).max(1.0);
        Rect::new(0.0, Title::HEIGHT, bounds.width, height)
    }

    /// Where a window of `bounds` shows the recording, in its pixels.
    pub fn screen(bounds: Size, scale: f64, recording: PixelSize) -> Rect {
        let top = (Title::HEIGHT * scale).round();
        let height = (bounds.height - top - (ROW * scale).round()).max(1.0);
        let whole = Rect::from(recording);
        let zoom = (bounds.width / whole.width).min(height / whole.height);
        let (width, tall) = (whole.width * zoom, whole.height * zoom);
        Rect::new(
            ((bounds.width - width) / 2.0).round(),
            top + ((height - tall) / 2.0).round(),
            width.round().max(1.0),
            tall.round().max(1.0),
        )
    }

    pub fn new(platform: Platform, keys: Rc<Keymap>, timeline: Timeline, item: Item) -> Self {
        let saved = item.meta.trim;
        let whole = [0, timeline.0.len() - 1];
        let handles = saved.map_or(whole, |range| {
            [timeline.nearest(range.start), timeline.nearest(range.end)]
        });
        let handles = if handles[0] < handles[1] {
            handles
        } else {
            whole
        };
        let mut title = Title::new(platform, keys.clone(), item.name());
        title.slip.outlined = true;
        title.hint_in_row = true;
        Self {
            at: timeline.0[handles[0]],
            timeline,
            title,
            keys,
            bytes: bytes(&item),
            item,
            handles,
            undo: if handles == whole {
                Vec::new()
            } else {
                vec![whole]
            },
            redo: Vec::new(),
            grab: None,
            before: handles,
            playing: false,
            saved,
            busy: None,
            stop: Stop::default(),
            queue: VecDeque::new(),
            waiting: None,
            exporting: false,
            copied: None,
            cursor: Cursor::Arrow,
            until: None,
            cover: None,
            pulled: false,
            dragged: Label::default(),
            touched: false,
            closing: false,
            theme: Theme::new(View::default()),
            bounds: Rect::default(),
            bar: Rect::default(),
            play: Button::new(Face::Icon(icon("play"))),
            strip: Vec::new(),
            picture: None,
        }
    }

    pub fn current(&self) -> u64 {
        self.at
    }

    pub fn rebind(&mut self, keys: Rc<Keymap>) {
        self.title.rebind(keys.clone());
        self.keys = keys;
    }

    pub fn shows(&self, range: Option<Range>) -> bool {
        self.trim() == range
    }

    pub fn saving(&self) -> bool {
        self.busy.is_some() || !self.queue.is_empty()
    }

    /// Ordered only after the answer to what is ordered now.
    pub fn is_queued(&self) -> bool {
        !self.queue.is_empty()
    }

    pub fn is_untouched(&self) -> bool {
        !self.touched && !self.saving()
    }

    pub fn revision(&self) -> Revision {
        Revision::from(&self.item)
    }

    pub fn tell(&mut self, status: Status) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.until = None;
        match status {
            Status::Said(_) => self.title.tell(Some(status), &mut out),
            status => self.title.upload(status, &mut out),
        }
        self.serve_slip(&mut out);
        out
    }

    pub fn picture(&mut self, picture: Image) -> Vec<Effect<Command>> {
        self.picture = Some(picture);
        self.redraw()
    }

    pub fn show_strip(&mut self, strip: Vec<Image>) -> Vec<Effect<Command>> {
        self.strip = strip;
        self.redraw()
    }

    pub fn tick(&mut self, time: u64) -> Vec<Effect<Command>> {
        if !self.playing {
            return Vec::new();
        }
        let range = self.selected();
        let mut out = vec![Effect::Redraw(self.row())];
        self.at = time.clamp(range.start, range.end);
        if time >= range.end {
            // The end itself is the first frame outside: End Here would add it.
            self.at = self.timeline.0[self.handles[1] - 1];
            self.stop(&mut out);
        } else {
            out.push(Effect::WakeAfter(TICK));
        }
        out
    }

    pub fn save(&mut self) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.store(None, &mut out);
        out
    }

    pub fn pull(&mut self, asked: ear::Command, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        match asked {
            ear::Command::Pressed => {
                self.touched = true;
                self.stop(&mut out);
                self.store(None, &mut out);
                self.dragged = self.title.label();
            }
            ear::Command::Pulled => {
                self.pulled = true;
                self.start_drag(&mut out);
            }
            ear::Command::Released => {
                if std::mem::take(&mut self.pulled) {
                    self.say("Still saving — drag again", &mut out);
                }
            }
            ear::Command::Ended { dropped: true } => out.extend(self.close(text)),
            ear::Command::Ended { dropped: false } => {
                out.push(Effect::Command(Command::Hide(false)));
            }
        }
        out
    }

    /// A file without the cut on the screen is not dragged: then `stored` starts it.
    fn start_drag(&mut self, out: &mut Vec<Effect<Command>>) {
        self.pulled &= !self.dragged.is_refused();
        if !self.pulled || !self.is_kept() {
            return;
        }
        self.pulled = false;
        match self.dragged.hand_out(&self.item) {
            Ok(None) => {}
            Ok(Some(file)) => out.extend([
                Effect::Command(Command::Hide(true)),
                Effect::Command(Command::Drag(file)),
            ]),
            Err(_) => self.say("Could not prepare file — drag again", out),
        }
    }

    fn is_kept(&self) -> bool {
        !self.is_answering() && self.saved == self.trim()
    }

    /// Whether the history has `range` once all is answered.
    fn is_ordered(&self, range: Option<Range>) -> bool {
        match (self.queue.back(), &self.busy) {
            (Some(last), _) => last.range == range,
            // Asked to stop, it can still have been kept.
            (None, Some(last)) => last.range == range && !self.stop.is_asked(),
            (None, None) => self.saved == range,
        }
    }

    fn is_on_disk(&self) -> bool {
        let trim = self.trim();
        let mut ordered = self.busy.iter().chain(&self.queue);
        self.saved == trim && ordered.all(|one| one.range == trim)
    }

    /// The answer to `Command::Store`: the item, and whether it went to the clipboard or why there is
    /// no file for the output; else why the cut was not kept.
    pub fn stored(
        &mut self,
        cut: Result<(Item, Result<bool, &'static str>), &'static str>,
    ) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        let Some(Wanted { range, .. }) = self.busy.take() else {
            return out;
        };
        if self.title.status() == Some(&SAVING) {
            self.title.tell(None, &mut out);
        }
        let written = cut.is_ok();
        let stands = written || self.stop.is_asked();
        let failed = match cut {
            Ok((item, copied)) => {
                self.bytes = bytes(&item);
                self.item = item;
                self.saved = range;
                if copied == Ok(true) {
                    self.copied = range;
                    if !self.closing {
                        self.say("Copied", &mut out);
                    }
                }
                copied.err()
            }
            Err(why) => (!stands).then_some(why),
        };
        if let Some(why) = failed {
            self.queue.clear();
            self.pulled = false;
            out.extend(self.stay());
            self.title.tell(Some(Status::Failed(why)), &mut out);
        }
        self.store_next(&mut out);
        // An output was of another cut, or a stopped export of this one.
        if stands && !self.saving() && self.saved != self.trim() {
            if self.closing {
                self.keep(None, &mut out);
            } else {
                self.waiting.get_or_insert(Instant::now() + STORE_AFTER);
            }
        }
        self.start_drag(&mut out);
        self.title.keep(self.is_on_disk(), written, &mut out);
        self.show_title(&mut out);
        self.arm(&mut out);
        if self.closing && !self.is_answering() {
            out.push(Effect::Close);
        }
        out
    }

    fn is_answering(&self) -> bool {
        self.saving() || self.title.is_renaming()
    }

    /// The answer to `Command::Rename`.
    pub fn renamed(&mut self, item: Result<Item, &'static str>) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        if item.is_err() {
            out.extend(self.stay());
        }
        self.title.renamed(&mut self.item, item, &mut out);
        self.start_drag(&mut out);
        if self.closing && !self.is_answering() {
            out.push(Effect::Close);
        }
        out
    }

    /// The answer to a save: the file, or why there is none. `false`: the window is on its way out
    /// and says nothing.
    pub fn saved(
        &mut self,
        file: Result<PathBuf, &'static str>,
        text: &dyn TextMeasure,
    ) -> (bool, Vec<Effect<Command>>) {
        let mut out = Vec::new();
        if self.closing {
            return (false, out);
        }
        self.until = None;
        match file {
            Ok(file) => {
                let said = Status::Said("Copy saved");
                self.title.offer(said, Offer::Show(file), text, &mut out);
            }
            Err(why) => {
                self.title.tell(Some(Status::Failed(why)), &mut out);
            }
        }
        (true, out)
    }

    pub fn stay(&mut self) -> Vec<Effect<Command>> {
        let closing = std::mem::take(&mut self.closing);
        let shown = closing.then_some(Effect::Command(Command::Hide(false)));
        shown.into_iter().collect()
    }

    fn selected(&self) -> Range {
        let [start, end] = self.handles.map(|index| self.timeline.0[index]);
        Range { start, end }
    }

    fn trim(&self) -> Option<Range> {
        let selected = self.selected();
        (selected != self.timeline.range()).then_some(selected)
    }

    fn store(&mut self, output: Option<Output>, out: &mut Vec<Effect<Command>>) {
        self.title.keep_name(&self.item, Command::Rename, out);
        self.keep(output, out);
    }

    fn keep(&mut self, output: Option<Output>, out: &mut Vec<Effect<Command>>) {
        self.waiting = None;
        let range = self.trim();
        if output.is_some() || !self.is_ordered(range) {
            let press = Press::default();
            if let Some(output) = output {
                out.push(Effect::Command(Command::Pressed(output, press.clone())));
            }
            self.queue.push_back(Wanted {
                range,
                output,
                label: self.title.label(),
                press,
            });
            self.store_next(out);
        }
    }

    fn store_next(&mut self, out: &mut Vec<Effect<Command>>) {
        // First what needs no export any more.
        let ready = self.queue.iter().position(|next| next.range == self.saved);
        if self.busy.is_none()
            && let Some(next) = self.queue.remove(ready.unwrap_or(0))
        {
            self.stop = Stop::default();
            out.push(Effect::Command(Command::Store(Store {
                range: next.range,
                changed: next.range != self.saved,
                output: next.output,
                label: next.label.clone(),
                press: next.press.clone(),
                stop: self.stop.clone(),
            })));
            self.busy = Some(next);
        }
        if let Some(status) = self.progress() {
            self.until = None;
            self.title.tell(Some(status), out);
        }
    }

    /// While an output waits for an export.
    fn progress(&self) -> Option<Status> {
        let busy = self.busy.as_ref();
        let exports = busy.is_some_and(|busy| busy.range != self.saved);
        (exports && self.gives_out()).then_some(SAVING)
    }

    /// An output waits, for an export or for the history.
    pub fn gives_out(&self) -> bool {
        let mut ordered = self.busy.iter().chain(&self.queue);
        ordered.any(|one| one.output.is_some())
    }

    /// For a deletion. `true`: `stored` is still to come.
    pub fn stop_export(&self) -> bool {
        self.stop.ask();
        self.busy.is_some()
    }

    fn say(&mut self, what: &'static str, out: &mut Vec<Effect<Command>>) {
        self.title.tell(Some(Status::Said(what)), out);
        self.wake_after(NOTICE, out);
    }

    fn wake_after(&mut self, delay: Duration, out: &mut Vec<Effect<Command>>) {
        self.until = Some(Instant::now() + delay);
        self.arm(out);
    }

    /// The window has one timer, and the playback wakes often enough.
    fn arm(&self, out: &mut Vec<Effect<Command>>) {
        let first = self.until.into_iter().chain(self.store_at()).min();
        if let Some(first) = first.filter(|_| !self.playing) {
            let left = first.saturating_duration_since(Instant::now());
            out.push(Effect::WakeAfter(left));
        }
    }

    /// What ends the reason to wait calls `arm`.
    fn store_at(&self) -> Option<Instant> {
        let moving = matches!(self.grab, Some(Grab::Handle(..)));
        let waits = self.saving() || moving || self.title.is_deleting();
        self.waiting.filter(|_| !waits)
    }

    fn serve_slip(&mut self, out: &mut Vec<Effect<Command>>) {
        if let Some(stay) = self.title.slip.stay.take() {
            self.wake_after(stay, out);
        }
        if std::mem::take(&mut self.title.slip.check) {
            out.push(Effect::Command(Command::CheckLink));
        }
    }

    pub fn compare_clipboard(&mut self, change: isize) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.title.compare_clipboard(change, &mut out);
        out
    }

    fn redraw(&self) -> Vec<Effect<Command>> {
        vec![Effect::Redraw(self.bounds)]
    }

    fn show_title(&mut self, out: &mut Vec<Effect<Command>>) {
        let (undo, redo) = (!self.undo.is_empty(), !self.redo.is_empty());
        let uncopied = self.trim() != self.copied;
        self.title.show(undo, redo, uncopied, out);
        self.title.keep(self.is_on_disk(), false, out);
        let free = !self.gives_out() && !self.exporting;
        self.title.may_delete(free, out);
    }

    /// After `Command::Delete`.
    pub fn stays(&mut self, failed: Option<&'static str>) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.title.stays(failed, &mut out);
        self.arm(&mut out);
        out
    }

    pub fn may_delete(&mut self, may: bool) -> Vec<Effect<Command>> {
        self.exporting = !may;
        let mut out = Vec::new();
        self.show_title(&mut out);
        out
    }

    fn stop(&mut self, out: &mut Vec<Effect<Command>>) {
        if std::mem::take(&mut self.playing) {
            out.push(Effect::Command(Command::Pause));
            out.push(Effect::Redraw(self.row()));
            self.arm(out);
        }
    }

    fn toggle(&mut self, out: &mut Vec<Effect<Command>>) {
        if self.playing {
            return self.stop(out);
        }
        let range = self.selected();
        let last_frame = self.timeline.0[self.handles[1] - 1];
        if self.at < range.start || self.at >= last_frame {
            self.at = range.start;
        }
        self.playing = true;
        out.push(Effect::Command(Command::Play(range, self.at)));
        out.push(Effect::WakeAfter(TICK));
        out.push(Effect::Redraw(self.row()));
    }

    fn seek(&mut self, frame: usize, out: &mut Vec<Effect<Command>>) {
        self.stop(out);
        self.at = self.timeline.0[frame.min(self.timeline.0.len() - 2)];
        out.push(Effect::Command(Command::Seek(self.at)));
        out.push(Effect::Redraw(self.row()));
    }

    fn move_handle(&mut self, handle: usize, index: usize, out: &mut Vec<Effect<Command>>) {
        self.handles[handle] = if handle == 0 {
            index.min(self.handles[1] - 1)
        } else {
            index.clamp(self.handles[0] + 1, self.timeline.0.len() - 1)
        };
        self.seek(self.handles[handle] - handle, out);
    }

    fn commit(&mut self, before: [usize; 2], out: &mut Vec<Effect<Command>>) {
        if self.handles == before {
            return self.arm(out);
        }
        self.undo.push(before);
        self.redo.clear();
        self.edited(out);
    }

    fn edited(&mut self, out: &mut Vec<Effect<Command>>) {
        if self.title.status() != Some(&SAVING) {
            self.title.tell(None, out);
        }
        self.title.let_go(out);
        out.push(Effect::Command(Command::Edited));
        // Only outputs still wait for an older cut.
        self.queue.retain(|one| one.output.is_some());
        if let Some(busy) = &self.busy
            && busy.output.is_none()
            && busy.range != self.trim()
            && self.queue.iter().all(|one| one.range != busy.range)
        {
            self.stop.ask();
        }
        self.waiting = Some(Instant::now() + STORE_AFTER);
        self.arm(out);
    }

    fn perform(&mut self, id: &str, out: &mut Vec<Effect<Command>>) {
        let step = match id {
            "edit.undo" => self.undo.pop(),
            "edit.redo" => self.redo.pop(),
            _ => {
                if let Some((output, close)) = Output::ordered(id) {
                    self.hand_over(output, close, out);
                }
                return;
            }
        };
        if let Some(handles) = step {
            let now = std::mem::replace(&mut self.handles, handles);
            if id == "edit.undo" {
                self.redo.push(now);
            } else {
                self.undo.push(now);
            }
            self.edited(out);
            self.seek(self.handles[0], out);
        }
    }

    fn hand_over(&mut self, output: Output, close: bool, out: &mut Vec<Effect<Command>>) {
        // Of a recording there is only the file.
        let output = if output == Output::Copy {
            Output::CopyFile
        } else {
            output
        };
        self.title.keep_name(&self.item, Command::Rename, out);
        match (output, self.title.slip.status()) {
            (Output::Upload, Some(Status::Refused(receipt))) if self.is_kept() => {
                out.push(Effect::Command(Command::Reconnect(*receipt)));
            }
            _ => self.store(Some(output), out),
        }
        if close {
            self.stop(out);
            self.closing = true;
        }
    }

    fn row(&self) -> Rect {
        let height = self.theme.px(ROW);
        Rect {
            y: self.bounds.height - height,
            height,
            ..self.bounds
        }
    }

    fn area(&self) -> Rect {
        let top = self.theme.px(Title::HEIGHT);
        Rect {
            y: top,
            height: (self.row().y - top).max(1.0),
            ..self.bounds
        }
    }

    fn bar_x(&self, time: u64) -> f64 {
        let Range { start, end } = self.timeline.range();
        self.bar.x + self.bar.width * (time - start) as f64 / (end - start) as f64
    }

    fn time_at(&self, x: f64) -> u64 {
        let Range { start, end } = self.timeline.range();
        let fraction = ((x - self.bar.x) / self.bar.width).clamp(0.0, 1.0);
        start + ((end - start) as f64 * fraction).round() as u64
    }

    /// They stand outside of what stays, so they never cover it or each other.
    fn handle(&self, handle: usize) -> Rect {
        let width = self.theme.px(HANDLE);
        let x = self.bar_x(self.timeline.0[self.handles[handle]]);
        Rect {
            x: if handle == 0 { x - width } else { x },
            width,
            ..self.bar
        }
    }

    fn grab_at(&self, at: Point) -> Option<Grab> {
        if self.area().contains(at) {
            return Some(Grab::Picture);
        }
        let reach = self.theme.px(REACH);
        for handle in [0, 1] {
            let rect = self.handle(handle);
            let around = Rect {
                y: self.row().y,
                height: self.row().height,
                x: rect.x - if handle == 0 { reach } else { 0.0 },
                width: rect.width + reach,
            };
            if around.contains(at) {
                let edge = if handle == 0 { rect.right() } else { rect.x };
                return Some(Grab::Handle(handle, at.x - edge));
            }
        }
        let tall = Rect {
            y: self.row().y,
            height: self.row().height,
            ..self.bar
        };
        tall.contains(at).then_some(Grab::Head)
    }

    fn follow(&mut self, grab: Grab, at: Point, out: &mut Vec<Effect<Command>>) {
        match grab {
            Grab::Handle(handle, offset) => {
                let index = self.timeline.nearest(self.time_at(at.x - offset));
                if index != self.handles[handle] {
                    self.move_handle(handle, index, out);
                }
            }
            Grab::Head => {
                let frame = self.timeline.frame_at(self.time_at(at.x));
                if self.playing || self.timeline.0[frame] != self.at {
                    self.seek(frame, out);
                }
            }
            Grab::Picture => {}
        }
    }

    fn times(&self) -> String {
        let Range { start, end } = self.selected();
        let length = end - start;
        let at = self.at.clamp(start, end) - start;
        let fine = length < 10 * SECOND;
        format!("{} / {}", stamp(at, fine), stamp(length, fine))
    }

    fn kind(&self, selected: Range) -> String {
        let kind = self.item.output.extension().unwrap_or_default();
        let kind = kind.to_string_lossy().to_uppercase();
        let PixelSize { width, height } = self.item.meta.size;
        let length = |range: Range| (range.end - range.start) as f64;
        let whole = self.timeline.range();
        let file = self.saved.unwrap_or(whole);
        let about = if selected == file { "" } else { "~" };
        let megabytes = self.bytes as f64 / (1024.0 * 1024.0) * length(selected) / length(file);
        format!("{kind}  {width} × {height}  {about}{megabytes:.1} MB")
    }

    fn lay_out(&mut self, text: &dyn TextMeasure) {
        let t = self.theme;
        let row = self.row();
        let side = t.px(BUTTON);
        let top = row.y + ((row.height - side) / 2.0).round();
        self.play.control.rect = Rect::new(t.px(PADDING), top, side, side);
        // The numbers change, the strip stays.
        let whole = self.timeline.range();
        let widest =
            stamp(whole.end - whole.start, false).replace(|c: char| c.is_ascii_digit(), "0");
        let times = t.measure(text, &format!("{widest}.0 / {widest}.0")).width;
        let mut right = row.width - t.px(PADDING);
        if row.width >= t.px(ROOMY) {
            let kind = format!("~{}", self.kind(whole));
            right -= t.measure(text, &kind).width + t.px(GAP);
        }
        let left = self.play.control.rect.right() + t.px(GAP + HANDLE);
        let right = right - times - t.px(GAP + HANDLE);
        let height = t.px(STRIP);
        let y = row.y + ((row.height - height) / 2.0).round();
        self.bar = Rect::new(left, y, (right - left).max(1.0), height);
    }

    fn key(&mut self, key: Key, text: &dyn TextMeasure, out: &mut Vec<Effect<Command>>) -> bool {
        let frame = self.timeline.frame_at(self.at);
        match key {
            Key::Space => self.toggle(out),
            Key::ArrowLeft => self.seek(frame.saturating_sub(1), out),
            Key::ArrowRight => self.seek(frame + 1, out),
            Key::Escape if self.title.dismiss(out) => {}
            Key::Escape => out.extend(self.close(text)),
            _ => return false,
        }
        true
    }

    fn paint_strip(&self, canvas: &mut dyn Canvas) {
        let t = self.theme;
        let radius = t.px(5.0);
        let line = |width: f64| Stroke { width, dash: None };
        canvas.save();
        canvas.clip(&Path::rounded_rect(self.bar, radius));
        canvas.fill(&Path::rect(self.bar), t.text.with_alpha(26));
        let width = self.bar.width / self.strip.len().max(1) as f64;
        for (index, picture) in self.strip.iter().enumerate() {
            let cell = Rect {
                x: self.bar.x + index as f64 * width,
                width,
                ..self.bar
            };
            let whole = Rect::from(picture.size);
            let zoom = (cell.width / whole.width).max(cell.height / whole.height);
            let (wide, tall) = (whole.width * zoom, whole.height * zoom);
            let place = Rect::new(
                cell.x + (cell.width - wide) / 2.0,
                cell.y + (cell.height - tall) / 2.0,
                wide,
                tall,
            );
            canvas.save();
            canvas.clip(&Path::rect(cell));
            canvas.image(picture, place, Sampling::Smooth);
            canvas.restore();
        }
        let [left, right] = [self.handle(0), self.handle(1)];
        let shade = Color::BLACK.with_alpha(150);
        for away in [
            Rect {
                width: (left.x - self.bar.x).max(0.0),
                ..self.bar
            },
            Rect {
                x: right.right(),
                width: (self.bar.right() - right.right()).max(0.0),
                ..self.bar
            },
        ] {
            canvas.fill(&Path::rect(away), shade);
        }
        canvas.restore();

        let color = if self.trim().is_some() {
            t.accent
        } else {
            t.secondary
        };
        let edge = t.px(2.0);
        for y in [self.bar.y - edge / 2.0, self.bar.bottom() - edge / 2.0] {
            let width = (right.x - left.right()).max(0.0);
            let side = Rect::new(left.right(), y, width, edge);
            canvas.fill(&Path::rect(side), color);
        }
        for handle in [left, right] {
            let tall = Rect {
                y: handle.y - edge / 2.0,
                height: handle.height + edge,
                ..handle
            };
            canvas.fill(&Path::rounded_rect(tall, t.px(3.0)), color);
            let middle = tall.x + tall.width / 2.0;
            let grip =
                [-5.0, 5.0].map(|y| Point::new(middle, tall.y + tall.height / 2.0 + t.px(y)));
            canvas.stroke(&Path::polyline(&grip), line(t.px(1.5)), Color::WHITE);
        }
        let x = self.bar_x(self.at);
        let head = Rect::new(x, self.bar.y, 0.0, self.bar.height).inset(-t.px(1.5));
        let head = Rect {
            y: self.bar.y - t.px(4.0),
            height: self.bar.height + t.px(8.0),
            ..head
        };
        let rim = Path::rounded_rect(head.inset(-t.px(1.0)), t.px(2.5));
        canvas.fill(&rim, Color::BLACK.with_alpha(150));
        canvas.fill(&Path::rounded_rect(head, t.px(1.5)), Color::WHITE);

        if let Some(Grab::Handle(handle, _)) = self.grab {
            self.paint_label(canvas, handle);
        }
    }

    /// The time of the handle in the film. Over the strip: the player covers what is above the row.
    fn paint_label(&self, canvas: &mut dyn Canvas, handle: usize) {
        let t = self.theme;
        let of = self.handle(handle);
        let time = stamp(self.timeline.0[self.handles[handle]], true);
        let (padding, gap, height) = (t.px(6.0), t.px(5.0), t.px(20.0));
        let width = t.measure(canvas, &time).width + 2.0 * padding;
        let (before, after) = (of.x - gap - width, of.right() + gap);
        let x = match handle {
            0 if before >= self.bar.x => before,
            0 => after,
            _ if after + width <= self.bar.right() => after,
            _ => before,
        };
        let middle = of.y + of.height / 2.0;
        let label = Rect::new(x, middle - height / 2.0, width, height);
        t.raised(canvas, label, t.px(5.0), Color::rgb(40, 40, 44));
        t.text(canvas, &time, x + padding, middle, Color::WHITE);
    }
}

fn stamp(time: u64, fine: bool) -> String {
    let tenths = time / (SECOND / 10);
    let seconds = tenths / 10;
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    let mut stamp = if hours > 0 {
        format!("{hours}:{minutes:02}:{:02}", seconds % 60)
    } else {
        format!("{minutes}:{:02}", seconds % 60)
    };
    if fine {
        stamp.push_str(&format!(".{}", tenths % 10));
    }
    stamp
}

impl Surface for Trim {
    type Command = Command;

    /// Waits for the export; hidden meanwhile, it comes back when the cut is not kept.
    fn close(&mut self, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.stop(&mut out);
        self.store(None, &mut out);
        self.closing = self.is_answering();
        out.push(if self.closing {
            Effect::Command(Command::Leave)
        } else {
            Effect::Close
        });
        out
    }

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let t = self.theme;
        canvas.fill(&Path::rect(self.bounds), t.backing);
        if let Some(picture) = &self.picture {
            let size = Size {
                width: self.bounds.width,
                height: self.bounds.height,
            };
            let screen = Self::screen(size, t.scale, self.item.meta.size);
            canvas.image(picture, screen, Sampling::Smooth);
        }

        let row = self.row();
        t.bar(canvas, row);
        let edge = Rect {
            height: t.px(1.0),
            ..row
        };
        canvas.fill(&Path::rect(edge), t.edge());
        self.play.face = Face::Icon(icon(if self.playing { "pause" } else { "play" }));
        t.group(canvas, self.play.control.rect);
        self.play.paint(canvas, &t);
        self.paint_strip(canvas);
        let middle = row.y + row.height / 2.0;
        let times = self.bar.right() + t.px(HANDLE + GAP);
        t.text(canvas, &self.times(), times, middle, t.text);
        if row.width >= t.px(ROOMY) {
            let kind = self.kind(self.selected());
            let width = t.measure(canvas, &kind).width;
            let left = row.right() - t.px(PADDING) - width;
            t.text(canvas, &kind, left, middle, t.secondary);
        }
        self.title.paint(canvas);
    }

    fn event(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        let input = matches!(
            event,
            Event::PointerDown { .. } | Event::KeyDown { .. } | Event::Perform(_)
        );
        if self.closing && input {
            return out;
        }
        self.touched |= input;
        if matches!(event, Event::Focus(_)) {
            self.title.slip.ask();
        }
        if input {
            self.title.withdraw(event, &mut out);
        }
        let (title, item) = (&mut self.title, &self.item);
        let taken = title.name_event(event, item, Command::Rename, &mut out);
        match *event {
            _ if taken => {}
            Event::KeyDown { .. } if self.title.is_naming() => {
                let action = self.keys.lookup(event, Some(Scope::Edit));
                if let Some((output, close)) = action.and_then(|one| Output::ordered(one.id)) {
                    self.hand_over(output, close, &mut out);
                }
            }
            Event::View(view) => {
                self.touched |= self.bounds != Rect::default();
                self.theme = Theme::new(view);
                self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
                self.title.set_view(view, text);
                self.title.place_field(&mut out);
                self.lay_out(text);
            }
            Event::Wake => {
                let now = Instant::now();
                if self.until.take_if(|at| *at <= now).is_some() {
                    if self.title.slip.expires() {
                        self.title.let_go(&mut out);
                    } else if !self.title.slip.is_copied()
                        && matches!(self.title.status(), Some(Status::Said(_)))
                    {
                        self.title.tell(self.progress(), &mut out);
                    }
                }
                if self.store_at().is_some_and(|at| at <= now) {
                    self.keep(None, &mut out);
                }
                if self.playing {
                    out.push(Effect::Command(Command::Tick));
                }
                self.arm(&mut out);
            }
            Event::Frame(passed) => self.title.step(passed, text, &mut out),
            Event::Focus(false) => self.stop(&mut out),
            Event::PointerDown {
                at,
                button: Pointer::Primary,
                ..
            } => {
                self.title.event::<Command>(event, text, &mut out);
                self.play.event(event, &mut out);
                self.before = self.handles;
                self.grab = None;
                if self.title.is_grip(at) {
                    out.push(Effect::MoveWindow);
                } else if !self.title.contains(at) && !self.play.control.rect.contains(at) {
                    self.grab = self.grab_at(at);
                    match self.grab {
                        Some(grab @ Grab::Handle(handle, _)) => {
                            self.follow(grab, at, &mut out);
                            self.seek(self.handles[handle] - handle, &mut out);
                        }
                        Some(grab) => self.follow(grab, at, &mut out),
                        None => out.push(Effect::MoveWindow),
                    }
                }
            }
            Event::PointerMove { at, .. } => {
                if let Some(grab) = self.grab {
                    self.follow(grab, at, &mut out);
                } else {
                    self.title.event::<Command>(event, text, &mut out);
                    self.play.event(event, &mut out);
                    let cursor = match self.grab_at(at) {
                        Some(Grab::Handle(..)) => Cursor::ResizeHorizontal,
                        _ => Cursor::Arrow,
                    };
                    if std::mem::replace(&mut self.cursor, cursor) != cursor {
                        out.push(Effect::Cursor(cursor));
                    }
                }
            }
            Event::PointerUp { at, .. } => {
                match self.title.event::<Command>(event, text, &mut out) {
                    Some(Clicked::Action(id)) => self.perform(id, &mut out),
                    Some(Clicked::Delete) => out.push(Effect::Command(Command::Delete)),
                    Some(Clicked::Library) => out.push(Effect::Command(Command::Library)),
                    Some(Clicked::Show(file)) => out.push(Effect::Command(Command::Reveal(file))),
                    Some(Clicked::Open(url)) => out.push(Effect::Command(Command::Open(url))),
                    Some(Clicked::CopyLink(link)) => {
                        out.push(Effect::Command(Command::CopyLink(self.revision(), link)));
                    }
                    None => {}
                }
                if self.play.event(event, &mut out) {
                    self.toggle(&mut out);
                }
                match self.grab.take() {
                    Some(Grab::Handle(..)) => self.commit(self.before, &mut out),
                    Some(Grab::Picture) if self.area().contains(at) => self.toggle(&mut out),
                    _ => {}
                }
            }
            Event::PointerLeave => {
                self.title.event::<Command>(event, text, &mut out);
                self.play.event(event, &mut out);
            }
            // Under the pointer the handle would jump.
            Event::KeyDown { .. } | Event::Perform(_) if self.grab.is_some() => {}
            Event::Perform(id) => self.perform(id, &mut out),
            Event::KeyDown {
                key,
                modifiers,
                repeat,
                ..
            } => {
                let plain = modifiers == Modifiers::default();
                let steps = matches!(key, Key::ArrowLeft | Key::ArrowRight);
                if !(plain && (!repeat || steps) && self.key(key, text, &mut out))
                    && let Some(action) = self.keys.lookup(event, Some(Scope::Edit))
                {
                    self.perform(action.id, &mut out);
                }
            }
            _ => {}
        }
        self.serve_slip(&mut out);
        let cover = self.title.slip.cover();
        // A player of another size is cut anew.
        let resized = cover.is_some() && matches!(event, Event::View(_));
        if std::mem::replace(&mut self.cover, cover) != cover || resized {
            out.push(Effect::Command(Command::Cover(cover)));
        }
        self.show_title(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::canvas::recording::{Op, RecordingCanvas};
    use crate::geometry::PixelSize;
    use crate::history::writer::Writer;
    use crate::history::writer::tests::Fake;
    use crate::keymap::Platform;

    fn window(root: &FilePath) -> Trim {
        let output = root.join("a.mp4");
        fs::write(&output, "whole").unwrap();
        let item = Item {
            output,
            meta: crate::history::Meta::new(
                1,
                PixelSize {
                    width: 1,
                    height: 1,
                },
            ),
        };
        let timeline = Timeline::new(vec![0, 40, 100, 140]).unwrap();
        let keys = Rc::new(Keymap::new(Platform::Mac));
        Trim::new(Platform::Mac, keys, timeline, item)
    }

    /// With ⌘.
    fn press(trim: &mut Trim, key: Key) -> Vec<Effect<Command>> {
        let modifiers = Modifiers {
            meta: true,
            ..Default::default()
        };
        let event = Event::KeyDown {
            key,
            modifiers,
            repeat: false,
            sign: None,
        };
        trim.event(&event, &RecordingCanvas::default())
    }

    fn cut(trim: &mut Trim, handle: usize, index: usize) {
        let (before, mut out) = (trim.handles, Vec::new());
        trim.move_handle(handle, index, &mut out);
        trim.commit(before, &mut out);
    }

    fn asked(effects: &[Effect<Command>]) -> Option<Store> {
        effects.iter().find_map(|effect| match effect {
            Effect::Command(Command::Store(store)) => Some(store.clone()),
            _ => None,
        })
    }

    #[test]
    fn an_output_has_the_cut_it_was_asked_for_and_an_uncut_one_is_the_original() {
        let root = tempfile::tempdir().unwrap();
        let mut trim = window(root.path());
        let of = |store: Option<Store>| store.map(|store| (store.range, store.changed));
        let copied = asked(&press(&mut trim, Key::KeyC));
        assert_eq!(of(copied), Some((None, false)));
        cut(&mut trim, 0, 1);
        // One at a time; the second has its own cut however the handles move meanwhile.
        assert_eq!(asked(&press(&mut trim, Key::KeyC)), None);
        press(&mut trim, Key::KeyZ);
        let next = asked(&trim.stored(Ok((trim.item.clone(), Ok(false)))));
        let cut = Some(Range {
            start: 40,
            end: 140,
        });
        assert_eq!(of(next), Some((cut, true)));
    }

    /// The timer after the pause.
    fn pause(trim: &mut Trim) -> Vec<Effect<Command>> {
        if let Some(at) = &mut trim.waiting {
            *at -= STORE_AFTER;
        }
        trim.event(&Event::Wake, &RecordingCanvas::default())
    }

    #[test]
    fn a_cut_is_stored_after_a_pause_and_an_output_right_after_a_change_has_the_newest() {
        let root = tempfile::tempdir().unwrap();
        let mut trim = window(root.path());
        let from = |start| Some(Range { start, end: 140 });
        cut(&mut trim, 0, 1);
        let early = trim.event(&Event::Wake, &RecordingCanvas::default());
        assert_eq!(asked(&early), None);
        // Another handle is being moved.
        trim.grab = Some(Grab::Handle(1, 0.0));
        assert_eq!(asked(&pause(&mut trim)), None);
        trim.grab = None;
        let first = asked(&pause(&mut trim)).unwrap();
        assert_eq!((first.range, first.output), (from(40), None));
        assert!(!trim.title.is_kept());

        cut(&mut trim, 0, 2);
        assert!(first.stop.is_asked());
        assert_eq!(asked(&press(&mut trim, Key::KeyC)), None);
        let second = asked(&trim.stored(Err("Stopped"))).unwrap();
        assert_eq!(second.range, from(100));
        assert_eq!(second.output, Some(Output::CopyFile));
        assert!(!trim.title.is_kept());
        trim.stored(Ok((trim.item.clone(), Ok(false))));
        assert!(trim.title.is_kept());
        assert_eq!(asked(&pause(&mut trim)), None);
    }

    #[test]
    fn a_change_while_an_output_waits_leaves_it_the_cut_of_its_press() {
        let root = tempfile::tempdir().unwrap();
        let mut trim = window(root.path());
        cut(&mut trim, 0, 1);
        let export = asked(&pause(&mut trim)).unwrap();
        press(&mut trim, Key::KeyC);
        cut(&mut trim, 0, 2);
        assert!(!export.stop.is_asked());
        let copied = asked(&trim.stored(Ok((trim.item.clone(), Ok(false))))).unwrap();
        assert_eq!(copied.output, Some(Output::CopyFile));
        assert_eq!((copied.range, copied.changed), (export.range, false));
        trim.stored(Ok((trim.item.clone(), Ok(false))));
        let last = asked(&pause(&mut trim)).unwrap();
        assert_eq!(last.range.unwrap().start, 100);
    }

    #[test]
    fn the_tab_waits_for_the_file_with_the_cut() {
        let root = tempfile::tempdir().unwrap();
        let mut trim = window(root.path());
        let text = RecordingCanvas::default();
        let dragged = |effects: &[Effect<Command>]| {
            let drags = |effect: &_| matches!(effect, Effect::Command(Command::Drag(_)));
            effects.iter().any(drags)
        };
        cut(&mut trim, 0, 1);
        assert!(asked(&trim.pull(ear::Command::Pressed, &text)).is_some());
        assert!(!dragged(&trim.pull(ear::Command::Pulled, &text)));
        assert!(dragged(&trim.stored(Ok((trim.item.clone(), Ok(false))))));

        cut(&mut trim, 1, 2);
        trim.pull(ear::Command::Pressed, &text);
        trim.pull(ear::Command::Pulled, &text);
        assert!(
            !dragged(&trim.stored(Err("Not saved"))),
            "the export failed"
        );
    }

    #[test]
    fn a_changed_range_is_exported_beside_the_source_and_a_failed_export_changes_nothing() {
        const SIZE: PixelSize = PixelSize {
            width: 1,
            height: 1,
        };
        let root = tempfile::tempdir().unwrap();
        let mut writer = Writer::open(Fake, root.path().into(), 30);
        let (orders, ordered) = mpsc::channel();
        let (sender, found) = mpsc::channel();
        let file = root.path().join("7/a.mp4");
        fs::create_dir(file.parent().unwrap()).unwrap();
        fs::write(&file, "movie").unwrap();
        writer.run(Order::Library(Box::new(move |history| {
            let item = history.as_mut().unwrap().adopt(7, file, SIZE);
            sender.send(item.unwrap().clone()).unwrap();
        })));
        let recording = Opened {
            item: found.recv().unwrap(),
            hold: Hold::default(),
            timeline: Timeline::new(vec![0, 40, 100]).unwrap(),
            movie: Some("samples"),
        };
        let range = Range {
            start: 40,
            end: 100,
        };
        let store = Store {
            range: Some(range),
            changed: true,
            output: None,
            label: Label::default(),
            press: Press::default(),
            stop: Stop::default(),
        };
        let exports = Exports::default();
        let mut trim = |store, fails: bool| {
            let (answer, answers) = mpsc::channel();
            let cut = move |from: &FilePath, to: &FilePath, asked, movie: &&str, _: &Stop| {
                assert_eq!((asked, *movie), (range, "samples"));
                assert_eq!(fs::read(from)?, b"movie");
                fs::write(to, "cut")?;
                if fails {
                    Err(io::ErrorKind::StorageFull.into())
                } else {
                    Ok(())
                }
            };
            let stored = Box::new(move |stored: Result<(Item, _), _>| {
                answer.send(stored.ok().map(|(item, _)| item)).unwrap();
            });
            exports.write(Fake, orders.clone(), &recording, store, cut, stored);
            assert!(exports.wait(Duration::from_secs(5)));
            writer.run(ordered.recv().unwrap());
            answers.recv().unwrap()
        };
        assert!(trim(store.clone(), true).is_none());
        assert_eq!(fs::read_dir(root.path().join("7")).unwrap().count(), 2);
        let item = trim(store.clone(), false).unwrap();
        assert_eq!(item.meta.trim, Some(range));
        assert_eq!(fs::read(&item.output).unwrap(), b"cut");
        let unchanged = Store {
            changed: false,
            ..store
        };
        assert_eq!(trim(unchanged, true).unwrap().output, item.output);
    }

    #[test]
    fn a_failure_is_not_covered_by_the_hint_of_a_button() {
        let root = tempfile::tempdir().unwrap();
        let mut trim = window(root.path());
        let text = RecordingCanvas::default();
        let size = Size {
            width: 600.0,
            height: 400.0,
        };
        let view = View {
            size,
            ..View::default()
        };
        trim.event(&Event::View(view), &text);
        let over = Event::PointerMove {
            at: trim.title.trash(),
            modifiers: Modifiers::default(),
        };
        trim.event(&over, &text);
        let says = |trim: &mut Trim, what: &str| {
            let mut canvas = RecordingCanvas::default();
            trim.paint(&mut canvas);
            let mut ops = canvas.0.iter();
            ops.any(|op| matches!(op, Op::Text(said, ..) if said == what))
        };
        assert!(says(&mut trim, "Delete"));
        trim.stays(Some("Could not delete"));
        assert!(says(&mut trim, "Could not delete") && !says(&mut trim, "Delete"));
    }

    #[test]
    fn a_resized_player_is_cut_anew() {
        let root = tempfile::tempdir().unwrap();
        let mut trim = window(root.path());
        let text = RecordingCanvas::default();
        let resize = |trim: &mut Trim, height| {
            let view = View {
                size: Size {
                    width: 800.0,
                    height,
                },
                ..View::default()
            };
            let cut = |effect: &_| matches!(effect, Effect::Command(Command::Cover(Some(_))));
            trim.event(&Event::View(view), &text).iter().any(cut)
        };
        assert!(!resize(&mut trim, 500.0));
        trim.tell(Status::Failed("Upload failed"));
        trim.event(&Event::Frame(Duration::MAX), &RecordingCanvas::default());
        assert!(resize(&mut trim, 800.0));
    }
}
