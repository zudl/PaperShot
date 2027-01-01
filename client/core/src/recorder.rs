//! A recording from the chosen area to the order for the history, and the bar beside it.

pub mod area;
pub mod mp4;

use std::path::{Path as FilePath, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use std::{fs, io};

use crate::canvas::{Canvas, Color, Font, Path, TextMeasure};
use crate::captures::{self, Captures, Question};
use crate::event::{Event, View};
use crate::geometry::{PixelRect, PixelSize, Point, Rect, Size, Transform};
use crate::history::writer::{self, Kept, Order, Recorded};
use crate::history::{DELETED, now};
use crate::keymap::Platform;
use crate::settings::{Format, Quality, Recording, Scale};
use crate::surface::{Effect, Surface};
use crate::widgets::{Button, Face, Theme};

/// A longer GIF is too large to send.
pub const GIF_LIMIT: Duration = Duration::from_secs(60);
/// A still screen sends no frames: the file gets the last one this often, or a kill would lose all
/// of it.
pub const HOLD: Duration = Duration::from_secs(1);
/// Smaller areas are slips of the pointer.
pub const MIN_SIDE: u32 = 16;
/// A player decodes from the last whole picture to the one it seeks: this bounds the time.
pub const WHOLE_AFTER: Duration = Duration::from_secs(10);
/// The largest frame of the hardware H.264 encoder, in either orientation.
const MAX_LONG: f64 = 4096.0;
const MAX_SHORT: f64 = 2304.0;
const RED: Color = Color::rgb(0xFF, 0x3B, 0x30);
/// Until then there is nothing to lose.
const ASK_AFTER: Duration = Duration::from_secs(3);
/// Logical, between the area with its border and what is beside it.
const BESIDE: f64 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// What to record, in pixels of the display.
    pub area: PixelRect,
    pub size: PixelSize,
    pub frame_rate: u8,
    /// Not for a GIF.
    pub encoding: Encoding,
}

/// How H.264 is made, the same on every system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoding {
    /// Bits per second, reached only by a film: a still screen is sharp for less.
    pub most: u32,
    /// The quantizer (0 to 51) of a picture that is good enough. From 34 on small digits are misread.
    pub finest: u8,
    /// A whole picture comes after so many, or after `WHOLE_AFTER`.
    pub whole_after: u32,
}

impl Encoding {
    pub fn new(size: PixelSize, frame_rate: u32, quality: Quality) -> Self {
        let (bits_per_pixel, finest) = match quality {
            Quality::Low => (0.03, 31),
            Quality::Medium => (0.06, 26),
            Quality::High => (0.12, 22),
        };
        let pixels = f64::from(size.width) * f64::from(size.height);
        Self {
            most: (pixels * f64::from(frame_rate) * bits_per_pixel) as u32,
            finest,
            whole_after: frame_rate * 5,
        }
    }

    /// For a cut of a file with pictures of `bit_rate`, its average. A still recording has a low
    /// one, too low for the first picture of the cut.
    pub fn again(size: PixelSize, frame_rate: u32, bit_rate: u32) -> Self {
        let new = Self::new(size, frame_rate, Quality::Medium);
        Self {
            most: new.most.max(bit_rate),
            ..new
        }
    }
}

impl Plan {
    /// `density`: pixels per point of the display.
    pub fn new(mut area: PixelRect, density: f64, settings: &Recording) -> Self {
        let plan = |area, size, frame_rate: u8| Self {
            area,
            size,
            frame_rate,
            encoding: Encoding::new(size, frame_rate.max(1).into(), settings.quality),
        };
        if settings.format == Format::Gif {
            let width = area.width.min(settings.gif_max_width.into());
            let height = f64::from(area.height) * f64::from(width) / f64::from(area.width);
            let height = (height.round() as u32).max(1);
            return plan(area, PixelSize { width, height }, settings.gif_frame_rate);
        }
        // H.264 has even sides only; cutting a pixel keeps the others sharp.
        area.width &= !1;
        area.height &= !1;
        let (width, height) = (f64::from(area.width), f64::from(area.height));
        let wanted = match settings.scale {
            Scale::Native => 1.0,
            Scale::OneX => 1.0 / density,
            Scale::Height1080 => 1080.0 / height,
            Scale::Height720 => 720.0 / height,
        };
        let factor = wanted
            .min(MAX_LONG / width.max(height))
            .min(MAX_SHORT / width.min(height))
            .min(1.0);
        let even = |side: f64| ((side * factor / 2.0).round() as u32 * 2).max(2);
        let size = PixelSize {
            width: even(width),
            height: even(height),
        };
        plan(area, size, settings.frame_rate)
    }
}

pub trait Shell: writer::Shell + Sized {
    type Running;

    /// On the main thread.
    fn with_flow(act: impl FnOnce(&mut Flow<Self>));
    /// The clipboard keeps what it has until the file is there.
    fn claim_later(&self) -> Self::Claim;
    /// Nothing more is captured, the bar and the outline close. `keep`: a file is wanted. Once,
    /// also when the engine has ended by itself.
    fn end(&self, recording: &Self::Running, keep: bool);
    /// Calls `Flow::tick` every second until the end.
    /// The first picture is taken: it shows that it records, and counts.
    fn count(&self, recording: &Self::Running);
    fn show(&self, recording: &Self::Running, elapsed: Duration);
    /// `true`: what follows on the screen is of the end, and is in the picture only after `false`. A
    /// recording that ends meanwhile ended when it began.
    fn hold(&self, recording: &Self::Running, on: bool);
    /// In the tray; empty: nothing.
    fn status(&self, note: &str);
    fn beep(&self);
}

struct Active<S: Shell> {
    recording: S::Running,
    link: Link,
    format: Format,
    began: Option<Instant>,
    saving: bool,
    claim: Option<S::Claim>,
}

/// The recording in progress, until its file is in the history. On the main thread.
pub struct Flow<S: Shell> {
    shell: S,
    active: Option<Active<S>>,
}

impl<S: Shell> Flow<S> {
    pub fn new(shell: S) -> Self {
        Self {
            shell,
            active: None,
        }
    }

    pub fn running(&self) -> Option<&S::Running> {
        let active = self.active.as_ref().filter(|active| !active.saving);
        active.map(|active| &active.recording)
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// `false`: there is nothing to stop, the user chooses what to record.
    pub fn toggle(&mut self) -> bool {
        if !self.is_saving() {
            self.stop();
        }
        self.active.is_some()
    }

    /// `true`: the user is told.
    pub fn is_saving(&self) -> bool {
        let saving = self.active.as_ref().is_some_and(|active| active.saving);
        if saving {
            let why = "Try again in a moment.".into();
            self.shell.fail("Saving the last recording…", why);
        }
        saving
    }

    /// What of `area` can be recorded now. `None`: nothing, and the user knows.
    pub fn area(&self, area: PixelRect, display: PixelSize) -> Option<PixelRect> {
        if self.is_saving() {
            return None;
        }
        // The monitor may have shrunk since the area was chosen.
        let area = area.within(display);
        if area.width < MIN_SIDE || area.height < MIN_SIDE || self.active.is_some() {
            self.shell.beep();
            return None;
        }
        Some(area)
    }

    pub fn begin(&mut self, recording: S::Running, link: Link, settings: &Recording) {
        self.active = Some(Active {
            recording,
            link,
            format: settings.format,
            began: None,
            saving: false,
            claim: None,
        });
        writer::changed(&self.shell);
    }

    #[cfg(test)]
    pub(crate) fn began(&mut self, ago: Duration) {
        self.active.as_mut().unwrap().began = Instant::now().checked_sub(ago);
    }

    fn started(&mut self) {
        if let Some(active) = self.active.as_mut().filter(|active| !active.saving) {
            active.began = Some(Instant::now());
            self.shell.count(&active.recording);
        }
        self.tick();
    }

    pub fn tick(&self) {
        if let Some(active) = self.active.as_ref().filter(|active| !active.saving)
            && let Some(began) = active.began
        {
            let elapsed = began.elapsed();
            self.shell.show(&active.recording, elapsed);
            self.shell.status(&time(elapsed, active.format));
        }
    }

    pub fn hold(&self, on: bool) {
        if let Some(recording) = self.running() {
            self.shell.hold(recording, on);
        }
    }

    pub fn stop(&mut self) {
        if self.running().is_some() {
            self.retire(true);
        }
    }

    pub fn discard(&mut self) {
        if self.running().is_some() {
            if let Some(Active { link, .. }) = &self.active {
                let _ = link.controls.as_ref().map(|open| open.send(()));
            }
            self.retire(false);
        }
    }

    /// `kept`: a file follows.
    fn ended(&mut self, kept: bool) {
        self.retire(kept);
        if kept {
            self.shell.status("Saving…");
        }
    }

    /// Nothing more is captured. `keep`: a file follows, for the clipboard too.
    fn retire(&mut self, keep: bool) {
        if let Some(active) = &mut self.active {
            if std::mem::replace(&mut active.saving, true) {
                return;
            }
            active.claim = keep.then(|| self.shell.claim_later());
            self.shell.end(&active.recording, keep);
            active.link.controls = None;
            writer::changed(&self.shell);
        }
    }

    /// The place on the clipboard for the file.
    pub fn claim(&mut self) -> Option<S::Claim> {
        self.active.as_mut()?.claim.take()
    }

    fn settled(&mut self) {
        self.active = None;
        self.shell.status("");
        writer::changed(&self.shell);
    }

    /// `false`: the file is not finished in time.
    pub fn wait(&self, limit: Duration) -> bool {
        self.active.as_ref().is_none_or(|active| {
            let done = active.link.done.recv_timeout(limit);
            done != Err(RecvTimeoutError::Timeout)
        })
    }
}

/// Asks first when there is something to lose; the recording goes on meanwhile.
pub fn discard<S: captures::Shell>(captures: &Captures<S>) {
    let flow = captures.recording.borrow();
    let Some(active) = flow.active.as_ref().filter(|active| !active.saving) else {
        return;
    };
    let long = |began: Instant| began.elapsed() >= ASK_AFTER;
    let asks = active.began.is_some_and(long);
    let shell = flow.shell.clone();
    // The recording can end under the question.
    drop(flow);
    let question = Question {
        title: "Discard the recording?".into(),
        details: "It is still running.".into(),
        act: "Discard",
        more: None,
        leave: "Keep Recording",
        careful: true,
    };
    captures.recording.borrow().hold(asks);
    if !asks || shell.ask(&question) {
        captures.recording.borrow_mut().discard();
    } else {
        captures.recording.borrow().hold(false);
    }
}

pub struct Taken {
    pub finished: Option<PixelSize>,
    pub why: Option<String>,
}

pub struct Link {
    /// While the user can discard; a message: they did.
    controls: Option<Sender<()>>,
    done: Receiver<()>,
}

/// One recording, on a thread of its own.
pub struct Job<S: Shell> {
    shell: S,
    history: PathBuf,
    orders: Sender<Order<S>>,
    format: Format,
    stored: Kept<S>,
    controls: Receiver<()>,
    _done: Sender<()>,
}

const KEPT: &str = "Saved to the Library.";
const LATER: &str = concat!(
    "The unfinished file was kept, and ",
    env!("APP_NAME"),
    " will try again next time it starts."
);

impl<S: Shell> Job<S> {
    pub fn new(
        shell: S,
        history: PathBuf,
        orders: Sender<Order<S>>,
        format: Format,
        stored: Kept<S>,
    ) -> (Self, Link) {
        let (open, controls) = mpsc::channel();
        let (_done, done) = mpsc::channel();
        let job = Self {
            shell,
            history,
            orders,
            format,
            stored,
            controls,
            _done,
        };
        let controls = Some(open);
        (job, Link { controls, done })
    }

    /// `take` writes the file until the end and calls back after the first frame. `None`: there is
    /// nothing to keep.
    pub fn run(self, take: impl FnOnce(&FilePath, &dyn Fn()) -> Result<Option<Taken>, String>) {
        let shell = self.shell;
        let settled: fn() = || S::with_flow(Flow::settled);
        let created_at = now();
        let directory = match new_directory(&self.history, created_at) {
            Ok(directory) => directory,
            Err(error) => {
                shell.post(|| S::with_flow(|flow| flow.ended(false)));
                shell.fail("Could not record the screen.", error.to_string());
                return shell.post(settled);
            }
        };
        let extension = match self.format {
            Format::Mp4 => "mp4",
            Format::Gif => "gif",
        };
        let file = directory.join(format!("{}.{extension}", shell.local_time()));

        let taken = take(&file, &|| shell.post(|| S::with_flow(Flow::started)));
        let kept = matches!(taken, Ok(Some(_)));
        shell.post(move || S::with_flow(|flow| flow.ended(kept)));
        // The user can discard it until its bar is closed.
        let discarded = self.controls.recv().is_ok();
        let taken = match taken {
            Ok(Some(taken)) if !discarded => taken,
            nothing => {
                // Left under its name, the next start would recover it.
                let gone = self.history.join(format!("{DELETED}{created_at}"));
                match fs::rename(&directory, &gone) {
                    Ok(()) => drop(fs::remove_dir_all(gone)),
                    Err(error) => {
                        shell.fail("Could not delete the recording.", error.to_string());
                    }
                }
                if let Err(why) = nothing
                    && !discarded
                {
                    shell.fail("Could not record the screen.", why);
                }
                return shell.post(settled);
            }
        };
        // Only a whole file goes to the history: without `meta.json` the next start tries again.
        let size = taken.finished.map_or_else(|| shell.recover(&file), Ok);
        let finished = size.map_err(|error| error.to_string()).and_then(|size| {
            let recorded = Recorded {
                created_at,
                file,
                size,
                stored: self.stored,
                settled,
            };
            let sent = self.orders.send(Order::Recorded(recorded));
            sent.map_err(|_| "The Library is unavailable.".into())
        });
        let (what, note) = match finished {
            Ok(()) => ("The recording stopped.", taken.why.map(|why| (why, KEPT))),
            Err(error) => {
                shell.post(settled);
                let why = taken.why.unwrap_or(error);
                ("Could not finish the recording.", Some((why, LATER)))
            }
        };
        if let Some((why, note)) = note {
            shell.fail(what, format!("{}. {note}", why.trim_end_matches('.')));
        }
    }
}

/// Made by this process.
static BEGUN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The history can still be opening when a recording starts: to it an unfinished file looks like
/// what a killed process left.
pub(crate) fn is_begun(directory: &FilePath) -> bool {
    let begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner);
    begun.iter().any(|one| one == directory)
}

/// One that exists belongs to another item: nothing in it may be replaced or deleted.
fn new_directory(history: &FilePath, created_at: u64) -> io::Result<PathBuf> {
    fs::create_dir_all(history)?;
    let directory = history.join(created_at.to_string());
    // Locked before it can be seen.
    let mut begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner);
    fs::create_dir(&directory)?;
    begun.push(directory.clone());
    Ok(directory)
}

/// Where something of the logical `size` is: below the area, else above it, else over its lower
/// edge.
pub fn beside(area: PixelRect, visible: PixelRect, scale: f64, size: Size) -> PixelRect {
    let (area, visible) = (Rect::from(area), Rect::from(visible));
    let [width, height, gap] = [size.width, size.height, BESIDE].map(|side| (side * scale).round());
    let below = area.bottom() + gap;
    let above = area.y - gap - height;
    let y = if below + height <= visible.bottom() {
        below
    } else if above >= visible.y {
        above
    } else {
        area.bottom().min(visible.bottom()) - gap - height
    };
    let last = (visible.right() - width).max(visible.x);
    let x = area.x + (area.width - width) / 2.0;
    PixelRect::covering(Rect::new(
        x.clamp(visible.x, last).round(),
        y,
        width,
        height,
    ))
}

/// The sides just outside the area, or on its edge where the display ends: top, bottom, left,
/// right. `width` is logical.
pub fn outline(area: PixelRect, display: PixelRect, scale: f64, width: f64) -> [PixelRect; 4] {
    let line = (width * scale).round();
    let (area, display) = (Rect::from(area).inset(-line), Rect::from(display));
    let (left, top) = (area.x.max(display.x), area.y.max(display.y));
    let width = area.right().min(display.right()) - left;
    let height = area.bottom().min(display.bottom()) - top;
    [
        Rect::new(left, top, width, line),
        Rect::new(left, top + height - line, width, line),
        Rect::new(left, top, line, height),
        Rect::new(left + width - line, top, line, height),
    ]
    .map(PixelRect::covering)
}

pub fn time(elapsed: Duration, format: Format) -> String {
    let clock = |time: Duration| format!("{}:{:02}", time.as_secs() / 60, time.as_secs() % 60);
    match format {
        Format::Mp4 => clock(elapsed),
        Format::Gif => format!("{} / {}", clock(elapsed), clock(GIF_LIMIT)),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// On the chosen area, before the recording. Points are of the display.
    Grab(Point),
    /// The pointer moved while the area is held: the shell knows where it is.
    Follow {
        centred: bool,
    },
    Release,
    Nudge(i32, i32),
    Expand,
    Options,
    Change(Recording),
    OpenSettings,
    Record,
    Close,
    Stop,
    Hold(bool),
}

/// Logical. The system rounds the windows of Windows as much.
const CORNERS: f64 = 8.0;

fn red(dark: bool) -> Color {
    if dark {
        RED
    } else {
        Color::rgb(0xE0, 0x34, 0x2A)
    }
}

fn pill(platform: Platform, theme: &Theme, bounds: Rect) -> f64 {
    match platform {
        Platform::Mac | Platform::Linux => bounds.width.min(bounds.height) / 2.0,
        // A window has no transparent pixels there: only what the system cuts off is round.
        Platform::Windows => theme.px(CORNERS),
    }
}

const BOLD: Font = Font {
    size: 13.0,
    bold: true,
};

fn bold(theme: &Theme, measure: &dyn TextMeasure, text: &str) -> Size {
    let size = measure.measure(text, BOLD);
    Size {
        width: size.width * theme.scale,
        height: size.height * theme.scale,
    }
}

fn write_bold(
    theme: &Theme,
    canvas: &mut dyn Canvas,
    text: &str,
    left: f64,
    middle: f64,
    ink: Color,
) {
    let height = bold(theme, canvas, text).height;
    canvas.save();
    canvas.transform(Transform {
        scale_x: theme.scale,
        scale_y: theme.scale,
        dx: left.round(),
        dy: (middle - height / 2.0).round(),
    });
    canvas.text(text, BOLD, Point::default(), ink, None);
    canvas.restore();
}

pub struct Bar {
    format: Format,
    platform: Platform,
    elapsed: Duration,
    view: View,
    theme: Theme,
    bounds: Rect,
    button: Button,
    pressed: bool,
}

impl Bar {
    /// Logical.
    pub fn size(format: Format) -> Size {
        let width = match format {
            Format::Mp4 => 88.0,
            Format::Gif => 124.0,
        };
        Size {
            width,
            height: 34.0,
        }
    }

    pub fn new(format: Format, platform: Platform) -> Self {
        Self {
            format,
            platform,
            elapsed: Duration::ZERO,
            view: View::default(),
            theme: Theme::new(View::default()),
            bounds: Rect::default(),
            button: Button::new(Face::Icon(Path::default())),
            pressed: false,
        }
    }

    pub fn tick(&mut self, elapsed: Duration) -> Vec<Effect<Command>> {
        self.elapsed = elapsed;
        vec![Effect::Redraw(self.bounds)]
    }
}

impl Surface for Bar {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let theme = self.theme;
        let radius = pill(self.platform, &theme, self.bounds);
        theme.raised(canvas, self.bounds.inset(0.5), radius, red(self.view.dark));
        canvas.save();
        canvas.clip(&Path::rounded_rect(self.bounds, radius));
        self.button.paint(canvas, &theme);
        canvas.restore();
        let middle = self.bounds.height / 2.0;
        let (left, side) = (theme.px(14.0), theme.px(11.0));
        let square = Rect::new(left, (middle - side / 2.0).round(), side, side);
        canvas.fill(&Path::rounded_rect(square, theme.px(2.0)), Color::WHITE);
        let time = time(self.elapsed, self.format);
        let left = square.right() + theme.px(8.0);
        write_bold(&theme, canvas, &time, left, middle, Color::WHITE);
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        if let Event::View(view) = *event {
            self.view = view;
            self.theme = Theme::new(view);
            self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
            self.button.control.rect = self.bounds;
            return vec![Effect::Redraw(self.bounds)];
        }
        let mut effects = Vec::new();
        let was_pressed = self.pressed;
        match event {
            Event::PointerDown { .. } => self.pressed = true,
            Event::PointerUp { .. } => self.pressed = false,
            _ => {}
        }
        if self.button.event(event, &mut effects) {
            effects.push(Effect::Command(Command::Stop));
        } else if self.pressed != was_pressed {
            effects.push(Effect::Command(Command::Hold(self.pressed)));
        }
        effects
    }
}

pub struct Edge(pub Rect);

impl Edge {
    /// Logical.
    pub const WIDTH: f64 = 2.0;
    pub const COLOUR: Color = RED;
}

impl Surface for Edge {
    type Command = ();

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        canvas.fill(&Path::rect(self.0), Self::COLOUR);
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<()>> {
        if let Event::View(view) = *event {
            self.0 = Rect::new(0.0, 0.0, view.size.width, view.size.height);
            return vec![Effect::Redraw(self.0)];
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::canvas::Image;
    use crate::document::Document;
    use crate::gif;
    use crate::history::History;
    use crate::history::writer::tests::{Fake, TOLD};

    thread_local! {
        static FLOW: RefCell<Flow<Fake>> = const { RefCell::new(Flow { shell: Fake, active: None }) };
        static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn see(what: impl Into<String>) {
        SEEN.with_borrow_mut(|seen| seen.push(what.into()));
    }

    impl Shell for Fake {
        type Running = ();

        fn with_flow(act: impl FnOnce(&mut Flow<Self>)) {
            FLOW.with_borrow_mut(act);
        }
        fn claim_later(&self) {
            see("claim");
        }
        fn end(&self, (): &(), keep: bool) {
            see(format!("end {keep}"));
        }
        fn count(&self, (): &()) {
            see("count");
        }
        fn show(&self, (): &(), _: Duration) {}
        fn status(&self, note: &str) {
            see(format!("status {note}"));
        }
        fn hold(&self, _: &Self::Running, _: bool) {}
        fn beep(&self) {
            see("beep");
        }
    }

    /// Records with `take` and returns what is ordered.
    fn record(
        history: &FilePath,
        take: impl FnOnce(&FilePath, &dyn Fn()) -> Result<Option<Taken>, String>,
    ) -> Option<Recorded<Fake>> {
        let (orders, ordered) = mpsc::channel();
        let stored = Box::new(|_, _, _| {});
        let (job, link) = Job::new(Fake, history.into(), orders, Format::Mp4, stored);
        Fake::with_flow(|flow| flow.begin((), link, &Recording::default()));
        job.run(take);
        ordered.try_recv().ok().map(|order| match order {
            Order::Recorded(recorded) => recorded,
            _ => unreachable!(),
        })
    }

    fn taken(file: &FilePath, finished: bool, why: Option<&str>) -> Result<Option<Taken>, String> {
        fs::write(file, "movie").unwrap();
        let size = PixelSize {
            width: 1,
            height: 1,
        };
        Ok(Some(Taken {
            finished: finished.then_some(size),
            why: why.map(Into::into),
        }))
    }

    fn left(history: &FilePath) -> usize {
        fs::read_dir(history).unwrap().count()
    }

    #[test]
    fn a_stopped_recording_is_claimed_at_once_and_blocks_the_next_until_it_is_settled() {
        let history = tempfile::tempdir().unwrap();
        let area = PixelRect {
            x: 90,
            y: 0,
            width: 40,
            height: 40,
        };
        let display = PixelSize {
            width: 106,
            height: 100,
        };
        let recorded = record(history.path(), |file, started| {
            started();
            Fake::with_flow(Flow::stop);
            see("file");
            taken(file, true, None)
        });
        let recorded = recorded.unwrap();
        assert_eq!(recorded.file.file_name().unwrap(), "a.mp4");
        assert!(recorded.file.exists());
        Fake::with_flow(|flow| {
            assert!(flow.toggle(), "nothing else is chosen meanwhile");
            assert_eq!(flow.area(area, display), None);
            assert_eq!(flow.claim(), Some(()));
        });
        assert_eq!(TOLD.take().len(), 2);
        (recorded.settled)();
        let seen = SEEN.take();
        let expected = [
            "count",
            "status 0:00",
            "claim",
            "end true",
            "file",
            "status Saving…",
            "status ",
        ];
        assert_eq!(seen, expected);
        Fake::with_flow(|flow| {
            assert!(!flow.toggle());
            assert_eq!(flow.area(area, display).unwrap().width, 16);
            let narrow = PixelSize {
                width: 105,
                height: 100,
            };
            assert_eq!(flow.area(area, narrow), None);
        });
        assert_eq!(SEEN.take(), ["beep"]);
    }

    #[test]
    fn a_history_that_opens_during_a_recording_leaves_its_file_alone() {
        let root = tempfile::tempdir().unwrap();
        let open = || {
            let trash = |_: &FilePath| unreachable!();
            let render = Box::new(|_: &FilePath, _: &Document| unreachable!());
            History::open(root.path().into(), now(), 30, trash, render, gif::whole).unwrap()
        };
        let recorded = record(root.path(), |file, _| {
            let size = PixelSize {
                width: 2,
                height: 2,
            };
            let first = Image::new(size, vec![255; 16]);
            let writer = gif::Writer::open(file, &first, Duration::ZERO, 480).unwrap();
            assert!(open().items().is_empty());
            writer.finish(Duration::from_millis(100)).unwrap();
            Ok(Some(Taken {
                finished: Some(size),
                why: None,
            }))
        });
        assert!(recorded.unwrap().file.exists());
    }

    #[test]
    fn a_discard_during_file_finalization_prevents_publication() {
        let history = tempfile::tempdir().unwrap();
        let recorded = record(history.path(), |file, started| {
            started();
            Fake::with_flow(Flow::discard);
            taken(file, true, Some("The display was disconnected."))
        });
        assert!(recorded.is_none());
        assert_eq!(left(history.path()), 0);
        assert!(TOLD.take().is_empty());
        Fake::with_flow(|flow| assert!(!flow.toggle(), "settled"));
    }

    #[test]
    fn a_recording_without_a_frame_leaves_nothing_and_is_told() {
        let history = tempfile::tempdir().unwrap();
        let recorded = record(history.path(), |_, _| Err("No microphone.".into()));
        assert!(recorded.is_none());
        assert_eq!(left(history.path()), 0);
        assert_eq!(TOLD.take(), ["Could not record the screen. No microphone."]);
        Fake::with_flow(|flow| assert!(!flow.toggle(), "settled"));
    }

    #[test]
    fn a_file_that_cannot_be_finished_stays_and_never_reaches_the_history() {
        let history = tempfile::tempdir().unwrap();
        let recorded = record(history.path(), |file, _| {
            taken(file, false, Some("The disk is full."))
        });
        assert!(recorded.is_none());
        assert_eq!(left(history.path()), 1);
        let told = format!("Could not finish the recording. The disk is full. {LATER}");
        assert_eq!(TOLD.take(), [told]);
        Fake::with_flow(|flow| assert!(!flow.toggle(), "settled"));
    }

    #[test]
    fn a_directory_of_another_item_is_refused_and_untouched() {
        let history = tempfile::tempdir().unwrap();
        let made = new_directory(history.path(), 7).unwrap();
        fs::write(made.join("a.png"), "other").unwrap();
        assert!(new_directory(history.path(), 7).is_err());
        assert_eq!(fs::read(made.join("a.png")).unwrap(), b"other");
    }
}
