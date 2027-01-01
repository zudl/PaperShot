pub mod trim;

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::canvas::{Canvas, Color, Image, Path, Stroke, TextMeasure};
use crate::document::{Document, Source};
use crate::ear;
use crate::event::{Button, Event, Key, Modifiers, View};
use crate::geometry::{PixelRect, PixelSize, Point, Rect, Size};
use crate::history::writer::RENAME_FAILED;
use crate::history::{Item, Label, Revision};
use crate::keymap::{ACTIONS, Keymap, Platform, Scope};
use crate::surface::{Cursor, Effect, Surface};
use crate::title::{Clicked, Offer, Title};
use crate::toolbar::{Act, Dock, Field, State, Toolbar};
use crate::tools::{Annotator, Tool, ToolSettings, Wanted};
use crate::upload::{Status, Upload};
use crate::widgets::Theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Copy,
    CopyFile,
    Save,
    Upload,
}

impl Output {
    fn ordered(id: &str) -> Option<(Self, bool)> {
        Some(match id {
            "edit.copy" => (Self::Copy, false),
            "edit.copyAndClose" => (Self::Copy, true),
            "edit.save" => (Self::Save, false),
            "edit.upload" => (Self::Upload, false),
            _ => return None,
        })
    }

    /// Onto the clipboard at once. An upload leaves it alone until there is a link.
    pub fn copies(self) -> bool {
        matches!(self, Self::Copy | Self::CopyFile)
    }

    /// Needs a file that later edits leave alone.
    pub fn hands_out(self) -> bool {
        matches!(self, Self::CopyFile | Self::Save | Self::Upload)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    Output { output: Output, close: bool },
    Close,
    Zoom,
    ZoomStep(bool),
}

fn ordered(id: &str) -> Option<Ask> {
    Some(match id {
        "edit.zoomIn" => Ask::ZoomStep(true),
        "edit.zoomOut" => Ask::ZoomStep(false),
        "edit.zoomFit" => Ask::Zoom,
        _ => {
            let (output, close) = Output::ordered(id)?;
            Ask::Output { output, close }
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Holder {
    Toolbar,
    Canvas,
}

pub struct Session {
    platform: Platform,
    keymap: Rc<Keymap>,
    pub annotator: Annotator,
    source: Source,
    toolbar: Toolbar,
    /// To open once the toolbar shows the values applied before.
    next: Option<Field>,
    holder: Option<Holder>,
    over_toolbar: bool,
    remembered: ToolSettings,
}

impl Session {
    /// `density`: pixels of `original` per point.
    pub fn new(
        platform: Platform,
        keymap: Rc<Keymap>,
        original: Image,
        density: f64,
        document: Document,
        settings: ToolSettings,
    ) -> Self {
        let size = original.size;
        let mut annotator = Annotator::new(platform, size, document, settings.clone());
        annotator.density = density;
        Self {
            platform,
            annotator,
            source: Source::new(original),
            toolbar: Toolbar::new(platform, keymap.clone()),
            keymap,
            next: None,
            holder: None,
            over_toolbar: false,
            remembered: settings,
        }
    }

    pub fn set_view(&mut self, view: View) {
        self.toolbar.set_view(view);
    }

    pub fn rebind(&mut self, keymap: Rc<Keymap>) {
        self.keymap = keymap.clone();
        self.toolbar.rebind(keymap);
    }

    pub fn show<C>(
        &mut self,
        dock: Dock,
        window: bool,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) {
        self.annotator.resizing = window && self.sizing();
        // Else a lock left open would squeeze a later picture unnoticed.
        self.annotator.free &= self.annotator.resizing;
        let state = State {
            tool: self.annotator.tool(),
            target: self.annotator.target(),
            style: self.annotator.style(),
            waiting: self.annotator.waiting_crop(),
            output: self.annotator.output_size(),
            full: self.annotator.full_size(),
            undo: self.annotator.can_undo(),
            redo: self.annotator.can_redo(),
            window,
            free: self.annotator.free,
            limited: self.annotator.is_limited(),
            sample: (!self.annotator.has_selection()).then(|| {
                self.annotator.density
                    * if window {
                        self.annotator.magnified()
                    } else {
                        1.0
                    }
            }),
        };
        self.toolbar.show(state, dock, text, out);
        if let Some(field) = self.next.take() {
            self.toolbar.edit(field, out);
        }
    }

    fn sizing(&self) -> bool {
        self.toolbar.sizing() && self.annotator.tool() != Tool::Crop
    }

    pub fn changed_settings(&mut self) -> Option<[ToolSettings; 2]> {
        let settings = self.annotator.settings();
        if *settings == self.remembered {
            return None;
        }
        let before = std::mem::replace(&mut self.remembered, settings.clone());
        Some([before, settings.clone()])
    }

    pub fn finish<C>(&mut self, text: &dyn TextMeasure, out: &mut Vec<Effect<C>>) -> &Document {
        self.apply_entry(text, out);
        out.extend(self.annotator.finish_text());
        self.annotator.document()
    }

    /// As `finish`, before the picture moves: the native fields do not move with it.
    fn move_fields<C>(&mut self, text: &dyn TextMeasure, out: &mut Vec<Effect<C>>) {
        self.next = self.apply_entry(text, out);
        out.extend(self.annotator.finish_text());
    }

    /// `Esc`: `true` when there is nothing left to end.
    pub fn escape<C>(&mut self, text: &dyn TextMeasure, out: &mut Vec<Effect<C>>) -> bool {
        if self.toolbar.stop_sliding(out) {
            out.extend(self.annotator.drop_preview(text));
            return false;
        }
        if self.annotator.pulled_to().is_some() {
            out.extend(self.annotator.escape().unwrap_or_default());
            return false;
        }
        let typed = self.toolbar.finish(out).is_some();
        let sized = self.annotator.drop_size();
        if self.toolbar.close_popover(out) || typed || sized {
            return false;
        }
        match self.annotator.escape() {
            Some(effects) => {
                out.extend(effects);
                false
            }
            None => true,
        }
    }

    fn leave<C>(&mut self, text: &dyn TextMeasure, out: &mut Vec<Effect<C>>) {
        if !std::mem::replace(&mut self.over_toolbar, true) {
            self.toolbar.event(&Event::PointerLeave, out);
            out.extend(self.annotator.event(&Event::PointerLeave, text));
            out.push(Effect::Cursor(Cursor::Arrow));
        }
    }

    pub fn event<C>(
        &mut self,
        event: &Event,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Ask> {
        let ask = self.respond(event, text, out);
        if !self.toolbar.sizing() {
            self.annotator.commit_size();
        }
        ask
    }

    fn respond<C>(
        &mut self,
        event: &Event,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Ask> {
        match event {
            Event::PointerMove { at, .. } => {
                if let Some(act) = self.toolbar.event(event, out) {
                    self.act(act, text, out);
                }
                let over = match self.holder {
                    Some(holder) => holder == Holder::Toolbar,
                    None => self.toolbar.contains(*at),
                };
                if !over {
                    out.extend(self.annotator.event(event, text));
                } else if !self.over_toolbar {
                    out.extend(self.annotator.event(&Event::PointerLeave, text));
                    out.push(Effect::Cursor(Cursor::Arrow));
                }
                self.over_toolbar = over;
            }
            Event::PointerDown {
                at,
                button: Button::Primary,
                ..
            } => {
                let size = self.annotator.output_size();
                self.apply_entry(text, out);
                if self.toolbar.contains(*at) {
                    self.holder = Some(Holder::Toolbar);
                    if let Some(act) = self.toolbar.event(event, out) {
                        self.act(act, text, out);
                    }
                } else if self.annotator.holds_grip(*at) {
                    self.holder = Some(Holder::Canvas);
                    out.extend(self.annotator.event(event, text));
                } else if self.annotator.output_size() != size {
                    self.toolbar.close_popover(out);
                } else {
                    self.toolbar.close_popover(out);
                    self.holder = Some(Holder::Canvas);
                    out.extend(self.annotator.event(event, text));
                }
            }
            Event::PointerUp {
                button: Button::Primary,
                ..
            } => match self.holder.take() {
                Some(Holder::Toolbar) => {
                    let act = self.toolbar.event(event, out)?;
                    return self.act(act, text, out);
                }
                Some(Holder::Canvas) => out.extend(self.annotator.event(event, text)),
                None => {}
            },
            Event::Menu(_) => {
                let act = self.toolbar.event(event, out)?;
                return self.act(act, text, out);
            }
            Event::Text(content) if self.toolbar.typing() => self.toolbar.typed(content),
            Event::Focus(false) => {
                self.apply_entry(text, out);
                self.annotator.commit_size();
                self.toolbar.event(event, out);
                out.extend(self.annotator.event(event, text));
            }
            Event::PointerLeave => {
                self.over_toolbar = false;
                self.toolbar.event(event, out);
                out.extend(self.annotator.event(event, text));
            }
            Event::KeyDown { key, modifiers, .. } => {
                return self.key(event, *key, *modifiers, text, out);
            }
            Event::Perform(id) => return self.perform(id, text, out),
            Event::Text(_) | Event::Modifiers(_) => out.extend(self.annotator.event(event, text)),
            _ => {}
        }
        None
    }

    fn key<C>(
        &mut self,
        event: &Event,
        key: Key,
        modifiers: Modifiers,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Ask> {
        if key == Key::Escape {
            return self.escape(text, out).then_some(Ask::Close);
        }
        // A key during a drag would end it under the pointer.
        if self.holder == Some(Holder::Canvas) {
            return None;
        }
        if self.toolbar.typing() {
            if matches!(key, Key::Enter | Key::NumpadEnter | Key::Tab) {
                let field = self.apply_entry(text, out);
                if key == Key::Tab {
                    self.next = field.map(Toolbar::next);
                } else if !self.annotator.is_limited() {
                    self.toolbar.close_popover(out);
                }
                return None;
            }
            // The other actions wait for the end of typing; an output applies the field itself.
            let action = self.keymap.lookup(event, Some(Scope::Edit))?;
            return ordered(action.id);
        }
        let plain = modifiers == Modifiers::default();
        if plain && matches!(key, Key::Enter | Key::NumpadEnter) {
            if self.annotator.tool() == Tool::Crop {
                out.extend(self.annotator.apply_crop());
                return None;
            }
            let ended = self.annotator.finish_text();
            if !ended.is_empty() {
                out.extend(ended);
                return None;
            }
        }
        let action = self.keymap.lookup(event, Some(Scope::Edit))?;
        self.perform(action.id, text, out)
    }

    fn perform<C>(
        &mut self,
        id: &str,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Ask> {
        let action = ACTIONS.iter().find(|action| action.id == id)?;
        if let Some(effects) = self.annotator.perform(action, text) {
            out.extend(effects);
            return None;
        }
        ordered(id)
    }

    fn act<C>(
        &mut self,
        act: Act,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Ask> {
        let annotator = &mut self.annotator;
        match act {
            Act::Perform(id) => return self.perform(id, text, out),
            Act::Lock => {
                annotator.free = !annotator.free;
                self.next = Some(Field::Width);
            }
            Act::Colour(color) => {
                out.extend(annotator.restyle(|style| style.color = color, text));
            }
            Act::Width(width) => {
                out.extend(annotator.restyle(|style| style.width = width, text));
            }
            Act::ShowWidth(width) => {
                out.extend(annotator.preview(|style| style.width = width, text));
            }
            Act::Opacity(opacity) => {
                out.extend(annotator.restyle(|style| style.opacity = opacity, text));
            }
            Act::ShowOpacity(opacity) => {
                out.extend(annotator.preview(|style| style.opacity = opacity, text));
            }
            Act::Dashed => {
                out.extend(annotator.restyle(|style| style.dashed = !style.dashed, text));
            }
            Act::Fill(fill) => out.extend(annotator.restyle(|style| style.fill = fill, text)),
            Act::Look(look) => out.extend(annotator.restyle(|style| style.redact = look, text)),
            Act::Percent(percent) => {
                out.extend(annotator.resize(Wanted::Scale(f64::from(percent) / 100.0)));
            }
            Act::WholeCapture => out.extend(annotator.clear_crop()),
            Act::ApplyCrop => out.extend(annotator.apply_crop()),
            Act::Field(field) => {
                // The next size of the open sizes replaces the one before it: one step.
                if !annotator.is_sized() {
                    out.extend(annotator.finish_text());
                }
                self.next = Some(field);
            }
        }
        None
    }

    /// Closes the open field of the toolbar and uses its value; one without sense changes nothing.
    fn apply_entry<C>(
        &mut self,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Field> {
        let (field, typed) = self.toolbar.finish(out)?;
        let Some(typed) = typed else {
            return Some(field);
        };
        let typed = typed.trim();
        let length = typed.parse().ok().filter(|length: &u32| *length > 0);
        let annotator = &mut self.annotator;
        match field {
            Field::Colour => {
                if let Some(color) = parse_color(typed) {
                    out.extend(annotator.restyle(|style| style.color = color, text));
                }
            }
            Field::Width => {
                if let Some(length) = length {
                    out.extend(annotator.resize_side(true, length));
                }
            }
            Field::Height => {
                if let Some(length) = length {
                    out.extend(annotator.resize_side(false, length));
                }
            }
        }
        Some(field)
    }

    pub fn paint(&mut self, canvas: &mut dyn Canvas) {
        self.annotator.paint(canvas, &mut self.source);
    }

    pub fn paint_toolbar(&self, canvas: &mut dyn Canvas) {
        self.toolbar.paint(canvas);
    }

    pub fn platform(&self) -> Platform {
        self.platform
    }
}

fn parse_color(text: &str) -> Option<Color> {
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    let [_, r, g, b] = value.to_be_bytes();
    Some(Color::rgb(r, g, b))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Keep `document`, then hand its output over. Answered by `Editor::stored`.
    Store {
        document: Document,
        output: Option<Output>,
        label: Label,
    },
    Edited,
    Remember([ToolSettings; 2]),
    /// As `Store` for an upload, after a refused one: with the clipboard receipt of that upload.
    Reconnect(Option<isize>),
    Fit(PixelSize),
    Drag(PathBuf),
    /// Out of the way of a drag, or back; also after `Leave`.
    Hide(bool),
    /// Gone for the user, keyboard included; `Close` or `Hide(false)` follows.
    Leave,
    Open(String),
    CopyLink(Revision, Upload),
    /// Answered by `compare_clipboard`.
    CheckLink,
    Reveal(PathBuf),
    /// Answered by `Editor::renamed`.
    Rename(Label),
    Library,
    /// The capture and its files on the server.
    Delete,
}

const ZOOMS: (f64, f64) = (0.1, 8.0);
const ZOOM_STEPS: [f64; 9] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 8.0];
/// Of one notch of a wheel.
const NOTCH: f64 = 1.15;
/// How long the percentage stays after the last change.
const ZOOMED: Duration = Duration::from_secs(1);
/// Logical: around the picture while its corners can be pulled.
const GRIP_ROOM: f64 = 14.0;
const NOTICE: Duration = Duration::from_secs(3);
/// After the last edit, in Trim too, and after the first one that waits.
const STORE_AFTER: Duration = Duration::from_secs(1);
const STORE_WITHIN: Duration = Duration::from_secs(5);

/// Edits to store when their time comes.
struct Waiting {
    document: Document,
    at: Instant,
    by: Instant,
}

/// A `Store` without an answer.
struct Ordered {
    document: Document,
    copies: bool,
}

pub struct Editor {
    session: Session,
    title: Title,
    theme: Theme,
    surface: Rect,
    /// Of the capture, between the rows.
    area: Rect,
    shown: PixelRect,
    crop: PixelRect,
    /// Of the picture as it is shown. `None`: fit.
    zoom: Option<f64>,
    /// Of the percentage, a copied link and an answer in the title row.
    zoom_until: Option<Instant>,
    strip_until: Option<Instant>,
    said_until: Option<Instant>,
    fit: f64,
    /// Zoom and middle of the picture while a grip is pulled: it changes under a still pointer.
    held: Option<(f64, Point)>,
    sizing: bool,
    panning: bool,
    panned: Option<Point>,
    pointer: Point,
    /// Of the output at 100 % to `shown`.
    scale: (f64, f64),
    /// Pixels of the screen for one of the output at 100 %: a capture given out in points is as
    /// large as it was there.
    spread: f64,
    /// The point of `shown` in the middle of `area`.
    centre: Point,
    /// What the history has by its last answer; `None`: not known after a failure.
    saved: Option<Document>,
    /// The last finished step when it was not kept: not stored again by itself.
    refused: Option<Document>,
    /// What the title row says of a failed store.
    failed: Option<&'static str>,
    visible: Document,
    /// Its output shows `saved`.
    item: Item,
    waiting: Option<Waiting>,
    pending: VecDeque<Ordered>,
    pulled: bool,
    /// That of the last press on the tab.
    dragged: Label,
    /// What the clipboard got last, as far as this window knows.
    copied: Document,
    /// Else the capture has a shadow of its own, transparent at the corner.
    framed: bool,
    /// Else the next screenshot takes the place of the window.
    touched: bool,
    /// The user has closed the window; it goes when the edits are kept.
    closing: bool,
}

/// Logical, on a screen with `room`: a window that a picture of `size` fills between `rows`, at its
/// own size if it can.
fn around(size: PixelSize, scale: f64, room: Size, rows: f64, smallest: Size) -> Size {
    let (width, height) = (
        f64::from(size.width) / scale,
        f64::from(size.height) / scale,
    );
    let zoom = (room.width * 0.85 / width)
        .min((room.height * 0.85 - rows) / height)
        .min(1.0);
    Size {
        width: (width * zoom).ceil().max(smallest.width),
        height: ((height * zoom).ceil() + rows).max(smallest.height),
    }
}

impl Editor {
    /// `density`: pixels of `original` per point.
    pub fn new(
        platform: Platform,
        keymap: Rc<Keymap>,
        original: Image,
        density: f64,
        item: Item,
        settings: ToolSettings,
    ) -> Self {
        let framed = original.pixels.get(3).is_none_or(|alpha| *alpha == 255);
        let view = View::default();
        let title = Title::new(platform, keymap.clone(), item.name());
        let document = item.meta.document.clone();
        let spread = match platform {
            Platform::Mac => density / document.density(original.size, density),
            Platform::Windows | Platform::Linux => 1.0,
        };
        let output_size = document.output_size;
        let session = Session::new(platform, keymap, original, density, document, settings);
        Self {
            shown: session.annotator.shown(),
            crop: session.annotator.crop(),
            session,
            title,
            theme: Theme::new(view),
            surface: Rect::default(),
            area: Rect::default(),
            zoom: None,
            zoom_until: None,
            strip_until: None,
            said_until: None,
            fit: 1.0,
            held: None,
            sizing: false,
            panning: false,
            panned: None,
            pointer: Point::default(),
            scale: (1.0, 1.0),
            spread,
            centre: Point::default(),
            saved: (item.meta.rev == item.meta.output_rev).then(|| item.meta.document.clone()),
            refused: None,
            failed: None,
            visible: item.meta.document.clone(),
            item,
            waiting: None,
            pending: VecDeque::new(),
            pulled: false,
            dragged: Label::default(),
            copied: Document {
                output_size,
                ..Document::default()
            },
            framed,
            touched: false,
            closing: false,
        }
    }

    /// Logical: of both rows.
    const ROWS: f64 = Title::HEIGHT + Toolbar::HEIGHT;

    /// Logical: everything in the rows fits, and the tab beside the capture.
    pub const SMALLEST: Size = Size {
        width: Toolbar::WIDTH,
        height: Self::ROWS + 150.0,
    };

    pub fn first_shown(item: &Item, whole: PixelSize) -> PixelSize {
        item.meta.document.canvas(whole).size()
    }

    /// Logical, on a screen with `room`: the capture fills the window, at its own size if it can.
    pub fn window_size(capture: PixelSize, scale: f64, room: Size) -> Size {
        around(capture, scale, room, Self::ROWS, Self::SMALLEST)
    }

    pub fn is_untouched(&self) -> bool {
        !self.touched && self.pending.is_empty()
    }

    pub fn tell(&mut self, status: Status) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        match status {
            Status::Said(_) => self.title.tell(Some(status), &mut out),
            status => self.title.upload(status, &mut out),
        }
        self.serve_slip(&mut out);
        out
    }

    fn serve_slip(&mut self, out: &mut Vec<Effect<Command>>) {
        let slip = &mut self.title.slip;
        let stay = slip.stay.take();
        if std::mem::take(&mut slip.check) {
            out.push(Effect::Command(Command::CheckLink));
        }
        if let Some(stay) = stay {
            self.strip_until = Some(Instant::now() + stay);
            self.arm(out);
        }
    }

    /// The window has one timer: for the first of them.
    fn arm(&self, out: &mut Vec<Effect<Command>>) {
        // One store at a time: `stored` arms it again.
        let waiting = self.waiting.as_ref().filter(|_| self.pending.is_empty());
        let store_at = waiting.map(|waiting| waiting.at);
        let all = [self.zoom_until, self.strip_until, self.said_until, store_at];
        if let Some(first) = all.into_iter().flatten().min() {
            let left = first.saturating_duration_since(Instant::now());
            out.push(Effect::WakeAfter(left));
        }
    }

    pub fn compare_clipboard(&mut self, change: isize) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.title.compare_clipboard(change, &mut out);
        out
    }

    fn say(&mut self, what: &'static str, out: &mut Vec<Effect<Command>>) {
        self.title.tell(Some(Status::Said(what)), out);
        self.said_until = Some(Instant::now() + NOTICE);
        self.arm(out);
    }

    pub fn pull(&mut self, asked: ear::Command, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        match asked {
            ear::Command::Pressed => {
                self.touched = true;
                self.store(None, text, &mut out);
                self.dragged = self.title.label();
                self.refresh(text, &mut out);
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

    /// The answer to `Command::Store`: the item, or why the edits were not kept.
    pub fn stored(&mut self, item: Result<Item, &'static str>) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        // Not asked by this window: the item may show other edits than it does.
        let Some(Ordered { document, copies }) = self.pending.pop_front() else {
            return out;
        };
        let written = item.is_ok();
        match item {
            Ok(item) => {
                self.saved = Some(item.meta.document.clone());
                self.item = item;
                if copies {
                    self.copied = document;
                    let refused = self.title.status() == Some(&Status::Failed(RENAME_FAILED));
                    if !self.closing && !refused {
                        self.say("Copied", &mut out);
                    }
                }
            }
            Err(why) => {
                self.saved = None;
                // Else what was ordered later decides.
                if self.pending.is_empty() {
                    self.refused = Some(document);
                    out.extend(self.stay());
                }
                self.failed = Some(why);
                self.title.tell(Some(Status::Failed(why)), &mut out);
            }
        }
        self.start_drag(&mut out);
        if self.closing && !self.is_answering() {
            out.push(Effect::Close);
            return out;
        }
        if written
            && let Some(why) = self.failed.take()
            && self.title.status() == Some(&Status::Failed(why))
        {
            self.title.tell(None, &mut out);
        }
        self.title.keep(self.is_on_disk(), written, &mut out);
        self.show_title(&mut out);
        self.plan_store(&mut out);
        self.arm(&mut out);
        out
    }

    fn is_answering(&self) -> bool {
        !self.pending.is_empty() || self.title.is_renaming()
    }

    /// The answer to `Command::Rename`.
    pub fn renamed(&mut self, item: Result<Item, &'static str>) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        if item.is_err() {
            out.extend(self.come_back());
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
        self.pending
            .iter_mut()
            .for_each(|order| order.copies = false);
        self.come_back()
    }

    fn come_back(&mut self) -> Vec<Effect<Command>> {
        let closing = std::mem::take(&mut self.closing);
        let shown = closing.then_some(Effect::Command(Command::Hide(false)));
        shown.into_iter().collect()
    }

    pub fn rebind(&mut self, keymap: Rc<Keymap>) -> Vec<Effect<Command>> {
        self.session.rebind(keymap.clone());
        self.title.rebind(keymap);
        vec![Effect::Redraw(self.surface)]
    }

    /// A file without the last edits, a redaction too, is not dragged: then `stored` starts it.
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
            Err(_) => {
                self.say("Could not prepare file — drag again", out);
            }
        }
    }

    fn is_kept(&self) -> bool {
        !self.is_answering() && self.saved.as_ref() == Some(self.session.annotator.document())
    }

    /// Also while an output of what is there already is made.
    fn is_on_disk(&self) -> bool {
        let annotator = &self.session.annotator;
        let document = annotator.document();
        let mut ordered = self.pending.iter().map(|order| &order.document);
        !annotator.has_pending_crop()
            && self.saved.as_ref() == Some(document)
            && ordered.all(|ordered| ordered == document)
    }

    /// What the history has once all is answered.
    fn ordered(&self) -> Option<&Document> {
        let last = self.pending.back().map(|order| &order.document);
        last.or(self.saved.as_ref())
    }

    fn order(
        &mut self,
        document: Document,
        output: Option<Output>,
        out: &mut Vec<Effect<Command>>,
    ) {
        self.waiting = None;
        self.pending.push_back(Ordered {
            document: document.clone(),
            copies: output.is_some_and(Output::copies),
        });
        let label = self.title.label();
        out.push(Effect::Command(Command::Store {
            document,
            output,
            label,
        }));
    }

    fn plan_store(&mut self, out: &mut Vec<Effect<Command>>) {
        let finished = self.session.annotator.finished();
        self.refused.take_if(|refused| refused != finished);
        if self.refused.is_some() || self.ordered() == Some(finished) || self.title.is_deleting() {
            self.waiting = None;
            return;
        }
        let waiting = self.waiting.as_ref();
        if waiting.is_some_and(|waiting| waiting.document == *finished) {
            return;
        }
        let now = Instant::now();
        let by = waiting.map_or(now + STORE_WITHIN, |waiting| waiting.by);
        self.waiting = Some(Waiting {
            document: finished.clone(),
            at: by.min(now + STORE_AFTER),
            by,
        });
        self.arm(out);
    }

    fn store_waiting(&mut self, now: Instant, out: &mut Vec<Effect<Command>>) {
        if !self.pending.is_empty() {
            return;
        }
        if let Some(Waiting { document, .. }) = self.waiting.take_if(|waiting| waiting.at <= now) {
            self.order(document, None, out);
        }
    }

    pub fn save(&mut self, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.store(None, text, &mut out);
        out
    }

    pub fn revision(&self) -> Revision {
        Revision::from(&self.item)
    }

    pub fn shows(&self, document: &Document) -> bool {
        self.session.annotator.document() == document
    }

    fn notice_edit(&mut self, out: &mut Vec<Effect<Command>>) {
        let document = self.session.annotator.document();
        if self.visible != *document {
            self.visible = document.clone();
            self.title.tell(None, out);
            self.title.let_go(out);
            out.push(Effect::Command(Command::Edited));
        }
    }

    /// Keeps what the window shows, a crop that waits too, and hands it to `output`.
    fn store(
        &mut self,
        output: Option<Output>,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<Command>>,
    ) {
        self.apply_all(text, out);
        self.keep(output, out);
    }

    fn apply_all(&mut self, text: &dyn TextMeasure, out: &mut Vec<Effect<Command>>) {
        self.title.keep_name(&self.item, Command::Rename, out);
        self.session.finish(text, out);
        out.extend(self.session.annotator.apply_crop());
        self.session.annotator.fit_canvas(text);
    }

    fn keep(&mut self, output: Option<Output>, out: &mut Vec<Effect<Command>>) {
        self.notice_edit(out);
        let document = self.session.annotator.document();
        if output.is_some() || self.ordered() != Some(document) {
            self.order(document.clone(), output, out);
        }
    }

    fn zoom(&self) -> f64 {
        let held = self.held.map(|(zoom, _)| zoom);
        held.or(self.zoom).unwrap_or(self.fit)
    }

    fn full_fit(&self) -> f64 {
        match self.session.platform() {
            Platform::Mac => self.theme.scale / self.session.annotator.density,
            Platform::Windows | Platform::Linux => 1.0,
        }
    }

    /// A smaller output is shown smaller, a larger one fits too.
    fn fitting(&self) -> f64 {
        let shown = Rect::from(self.shown);
        let room = if self.sizing {
            self.area.inset(self.theme.px(GRIP_ROOM))
        } else {
            self.area
        };
        let across = room.width / (shown.width * self.scale.0.max(1.0));
        let down = room.height / (shown.height * self.scale.1.max(1.0));
        across.min(down).clamp(0.001, self.full_fit())
    }

    fn is_cut(&self) -> bool {
        let frame = self.session.annotator.frame();
        frame.width > self.area.width + 1.0 || frame.height > self.area.height + 1.0
    }

    fn place(&mut self) {
        self.fit = self.fitting();
        let full = self.zoom();
        let picture = Rect::from(self.shown);
        let axis = |start: f64, room: f64, length: f64, scale: f64, centre: &mut f64| {
            let zoom = full * scale;
            let mut shown = length * zoom;
            if zoom < 1.0 && scale == 1.0 && (room - shown).abs() < 2.0 {
                // Whole points of the window: no line of the backing beside the capture.
                shown = room;
            }
            if shown <= room {
                *centre = length / 2.0;
            } else {
                let half = room / 2.0 / zoom;
                *centre = centre.clamp(half, length - half);
            }
            let middle = *centre * shown / length;
            ((start + room / 2.0 - middle).round(), shown)
        };
        let area = self.area;
        let (x, width) = axis(
            area.x,
            area.width,
            picture.width,
            self.scale.0,
            &mut self.centre.x,
        );
        let (y, height) = axis(
            area.y,
            area.height,
            picture.height,
            self.scale.1,
            &mut self.centre.y,
        );
        let mut frame = Rect::new(x, y, width, height);
        if let Some((_, middle)) = self.held {
            frame.x = middle.x - width / 2.0;
            frame.y = middle.y - height / 2.0;
        }
        self.session.annotator.room = area;
        self.session.annotator.place(frame, self.theme.scale);
    }

    fn refresh(&mut self, text: &dyn TextMeasure, out: &mut Vec<Effect<Command>>) {
        self.session.annotator.fit_canvas(text);
        let shown = self.session.annotator.shown();
        let (across, down) = self.session.annotator.output_scale();
        let scale = (across * self.spread, down * self.spread);
        let mut moved = std::mem::replace(&mut self.scale, scale) != scale;
        let before = std::mem::replace(&mut self.shown, shown);
        if before != shown {
            let crop = self.session.annotator.crop();
            let cropped = std::mem::replace(&mut self.crop, crop) != crop;
            if cropped {
                self.zoom = None;
            }
            // What the user looks at closely stays there when a mark widens the canvas.
            self.centre.x += f64::from(before.x - shown.x);
            self.centre.y += f64::from(before.y - shown.y);
            self.place();
            // A window that has the room for a mark beside the capture stays as it is.
            if cropped || self.zoom.is_none() && self.fit < self.full_fit() {
                out.push(Effect::Command(Command::Fit(shown.size())));
            }
            moved = true;
        }
        let sizing = self.session.sizing();
        moved |= std::mem::replace(&mut self.sizing, sizing) != sizing;
        let pulled = self.session.annotator.pulled_to().is_some();
        if pulled != self.held.is_some() {
            let Rect {
                x,
                y,
                width,
                height,
            } = self.session.annotator.frame();
            let middle = Point::new(x + width / 2.0, y + height / 2.0);
            self.held = pulled.then(|| (self.zoom(), middle));
            moved = true;
        }
        if moved {
            self.place();
            out.push(Effect::Redraw(self.surface));
        }
        self.notice_edit(out);
        self.session.show(Dock::Bottom, true, text, out);
        self.show_title(out);
        self.plan_store(out);
    }

    fn show_title(&mut self, out: &mut Vec<Effect<Command>>) {
        let annotator = &self.session.annotator;
        let (undo, redo) = (annotator.can_undo(), annotator.can_redo());
        let uncopied = *annotator.document() != self.copied;
        self.title.show(undo, redo, uncopied, out);
        self.title.keep(self.is_on_disk(), false, out);
    }

    #[cfg(test)]
    pub fn deletes(&self) -> bool {
        self.title.deletes()
    }

    pub fn may_delete(&mut self, may: bool) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.title.may_delete(may, &mut out);
        out
    }

    /// After `Command::Delete`: what waits here is stored again.
    pub fn stays(&mut self, failed: Option<&'static str>) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        self.title.stays(failed, &mut out);
        self.plan_store(&mut out);
        out
    }

    /// The tool of the overlay where the capture was annotated.
    pub fn go_on_with(&mut self, tool: Tool, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = self.session.annotator.set_tool(tool);
        self.refresh(text, &mut out);
        out
    }

    /// The capture went to the clipboard with the marks it opens with.
    pub fn opened_copied(&mut self) -> Vec<Effect<Command>> {
        self.copied = self.session.annotator.document().clone();
        let mut out = Vec::new();
        self.show_title(&mut out);
        out
    }

    fn move_by(&mut self, delta: Point, out: &mut Vec<Effect<Command>>) {
        let zoom = self.zoom();
        self.centre.x -= delta.x / zoom / self.scale.0;
        self.centre.y -= delta.y / zoom / self.scale.1;
        self.place();
        out.push(Effect::Redraw(self.surface));
    }

    fn zoom_to(&mut self, next: f64, at: Point, out: &mut Vec<Effect<Command>>) {
        let zoom = self.zoom();
        let next = next.clamp(ZOOMS.0.min(self.fit), ZOOMS.1);
        let middle = Point::new(
            self.area.x + self.area.width / 2.0,
            self.area.y + self.area.height / 2.0,
        );
        // The point under the pointer stays there.
        let still = 1.0 / zoom - 1.0 / next;
        self.centre.x += (at.x - middle.x) * still / self.scale.0;
        self.centre.y += (at.y - middle.y) * still / self.scale.1;
        self.show_zoom(Some(next), out);
    }

    fn show_zoom(&mut self, zoom: Option<f64>, out: &mut Vec<Effect<Command>>) {
        self.zoom = zoom;
        self.place();
        self.zoom_until = Some(Instant::now() + ZOOMED);
        self.arm(out);
        out.push(Effect::Redraw(self.surface));
    }

    /// 100 % and all of the picture are never passed over.
    fn turn(&mut self, notches: f64, at: Point, out: &mut Vec<Effect<Command>>) {
        let (now, fit) = (self.zoom(), self.fit);
        let next = now * NOTCH.powf(notches);
        let (low, high) = (now.min(next), now.max(next));
        let passed = [fit, 1.0].into_iter().filter(|stop| {
            let still = (stop - now).abs() < 1e-9;
            !still && (low..=high).contains(stop)
        });
        let stop = passed.min_by(|a, b| (a - now).abs().total_cmp(&(b - now).abs()));
        if stop == Some(fit) {
            self.show_zoom(None, out);
        } else {
            self.zoom_to(stop.unwrap_or(next), at, out);
        }
    }

    fn pan(
        &mut self,
        event: &Event,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<Command>>,
    ) -> bool {
        match *event {
            Event::PointerMove { at, .. } => {
                self.pointer = at;
                if let Some(from) = self.panned {
                    self.panned = Some(at);
                    self.move_by(Point::new(at.x - from.x, at.y - from.y), out);
                }
            }
            Event::KeyDown {
                key: Key::Space,
                modifiers,
                ..
            } => {
                let starts = modifiers == Modifiers::default()
                    && self.session.holder.is_none()
                    && self.is_cut()
                    && self
                        .session
                        .keymap
                        .lookup(event, Some(Scope::Edit))
                        .is_none();
                if starts && !self.panning {
                    self.panning = true;
                    out.push(Effect::Cursor(Cursor::Move));
                }
                return self.panning;
            }
            Event::PointerDown {
                at,
                button: Button::Primary,
                ..
            } if self.panning && self.area.contains(at) && !self.session.toolbar.contains(at) => {
                self.panned = Some(at);
                out.push(Effect::Cursor(Cursor::Moving));
                return true;
            }
            Event::PointerUp { .. } if self.panned.is_some() => {
                self.panned = None;
                self.end_pan(text, out);
                return true;
            }
            Event::KeyUp {
                key: Key::Space, ..
            }
            | Event::Focus(false)
                if self.panning =>
            {
                self.panning = false;
                self.end_pan(text, out);
            }
            _ => {}
        }
        self.panned.is_some()
    }

    fn end_pan(&mut self, text: &dyn TextMeasure, out: &mut Vec<Effect<Command>>) {
        if self.panned.is_some() {
            return;
        }
        if self.panning {
            out.push(Effect::Cursor(Cursor::Move));
            return;
        }
        let (at, modifiers) = (self.pointer, Modifiers::default());
        self.session.event(&Event::PointerLeave, text, out);
        self.session
            .event(&Event::PointerMove { at, modifiers }, text, out);
    }

    fn paint_bars(&self, canvas: &mut dyn Canvas) {
        let (area, frame) = (self.area, self.session.annotator.frame());
        let (thick, gap) = (self.theme.px(4.0), self.theme.px(3.0));
        let bar = |start: f64, room: f64, first: f64, all: f64| {
            let length = (room * room / all).max(self.theme.px(24.0));
            let part = ((start - first) / (all - room)).clamp(0.0, 1.0);
            (all > room + 1.0).then_some((start + part * (room - length), length))
        };
        let across = bar(area.x, area.width, frame.x, frame.width);
        let down = bar(area.y, area.height, frame.y, frame.height);
        let across = across.map(|(x, width)| {
            let y = area.bottom() - gap - thick;
            Rect::new(x, y, width, thick)
        });
        let down = down.map(|(y, height)| {
            let x = area.right() - gap - thick;
            Rect::new(x, y, thick, height)
        });
        let line = Stroke {
            width: self.theme.px(1.0),
            dash: None,
        };
        for bar in across.into_iter().chain(down) {
            let shape = Path::rounded_rect(bar, thick / 2.0);
            canvas.stroke(&shape, line, Color::WHITE.with_alpha(130));
            canvas.fill(&shape, Color::BLACK.with_alpha(150));
        }
    }

    fn respond(
        &mut self,
        event: &Event,
        text: &dyn TextMeasure,
        out: &mut Vec<Effect<Command>>,
    ) -> Option<Ask> {
        let (title, item) = (&mut self.title, &self.item);
        if title.name_event(event, item, Command::Rename, out) {
            return None;
        }
        if title.is_naming() && matches!(event, Event::KeyDown { .. }) {
            // As in the fields of the toolbar.
            let action = self.session.keymap.lookup(event, Some(Scope::Edit))?;
            return ordered(action.id);
        }
        if !matches!(event, Event::View(_) | Event::Wake | Event::Frame(_))
            && self.pan(event, text, out)
        {
            return None;
        }
        match *event {
            Event::View(view) => {
                // Another display can only change the scale.
                let points = |size: Size, scale| (size.width / scale, size.height / scale);
                let before = Size {
                    width: self.surface.width,
                    height: self.surface.height,
                };
                self.touched |= self.surface != Rect::default()
                    && points(before, self.theme.scale) != points(view.size, view.scale);
                self.theme = Theme::new(view);
                self.surface = Rect::new(0.0, 0.0, view.size.width, view.size.height);
                let top = self.theme.px(Title::HEIGHT);
                let bottom = self.theme.px(Toolbar::HEIGHT);
                let height = (view.size.height - top - bottom).max(1.0);
                self.area = Rect::new(0.0, top, view.size.width.max(1.0), height);
                self.session.move_fields(text, out);
                self.session.set_view(view);
                self.title.set_view(view, text);
                self.title.place_field(out);
                self.place();
                return None;
            }
            Event::Scroll {
                at,
                delta,
                modifiers,
                notches,
            } => {
                let zooms = self.session.platform().command(modifiers);
                self.session.finish(text, out);
                if let Some(notches) = notches {
                    self.turn(notches, at, out);
                } else if zooms {
                    let factor = (delta.y / self.theme.px(200.0)).exp();
                    self.zoom_to(self.zoom() * factor, at, out);
                } else {
                    self.move_by(delta, out);
                }
                return None;
            }
            Event::Pinch { at, factor } => {
                self.session.finish(text, out);
                self.zoom_to(self.zoom() * factor, at, out);
                return None;
            }
            Event::PointerDown {
                at,
                button: Button::Primary,
                ..
            } => {
                let bar = self.title.contains(at);
                if bar {
                    self.session.finish(text, out);
                    self.session.toolbar.close_popover(out);
                    self.title.event::<Command>(event, text, out);
                }
                if self.title.is_grip(at) || self.session.toolbar.is_grip(at) {
                    out.push(Effect::MoveWindow);
                }
                if bar {
                    return None;
                }
            }
            Event::PointerMove { at, .. } => {
                let over = self.title.contains(at) && self.session.holder.is_none();
                if over {
                    self.session.leave(text, out);
                }
                // After it: the name has a cursor of its own.
                self.title.event(event, text, out);
                if over {
                    return None;
                }
            }
            Event::PointerUp { .. } => match self.title.event(event, text, out) {
                Some(Clicked::Action(id)) => return self.session.perform(id, text, out),
                Some(Clicked::Delete) => {
                    out.push(Effect::Command(Command::Delete));
                }
                Some(Clicked::Library) => out.push(Effect::Command(Command::Library)),
                Some(Clicked::Show(file)) => out.push(Effect::Command(Command::Reveal(file))),
                Some(Clicked::Open(url)) => out.push(Effect::Command(Command::Open(url))),
                Some(Clicked::CopyLink(link)) => {
                    out.push(Effect::Command(Command::CopyLink(self.revision(), link)));
                }
                None => {}
            },
            Event::PointerLeave => {
                self.title.event(event, text, out);
            }
            Event::Wake => {
                let now = Instant::now();
                let due = |until: &mut Option<Instant>| until.take_if(|at| *at <= now).is_some();
                if due(&mut self.zoom_until) {
                    out.push(Effect::Redraw(self.surface));
                }
                if due(&mut self.strip_until) && self.title.slip.expires() {
                    self.title.let_go(out);
                }
                if due(&mut self.said_until) && matches!(self.title.status(), Some(Status::Said(_)))
                {
                    self.title.tell(None, out);
                }
                self.store_waiting(now, out);
                self.arm(out);
                return None;
            }
            Event::Frame(passed) => {
                self.title.step(passed, text, out);
                return None;
            }
            _ => {}
        }
        let ask = self.session.event(event, text, out);
        self.session.annotator.fit_canvas(text);
        // What waits is not stored for a deletion, whose question takes the keyboard.
        if matches!(event, Event::Focus(false)) && !self.title.is_deleting() {
            self.keep(None, out);
        }
        ask
    }
}

impl Surface for Editor {
    type Command = Command;

    /// Waits for every answer to `Command::Store`, so none can reach a later window of the same
    /// item. Hidden meanwhile, it comes back when the edits are not kept.
    fn close(&mut self, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = self.save(text);
        self.closing = self.is_answering();
        out.push(if self.closing {
            Effect::Command(Command::Leave)
        } else {
            Effect::Close
        });
        out
    }

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        canvas.fill(&Path::rect(self.surface), self.theme.backing);
        canvas.save();
        canvas.clip(&Path::rect(self.area));
        self.session.paint(canvas);
        let shown = self.session.annotator.frame();
        if self.framed && shown != self.area {
            let line = Stroke {
                width: self.theme.px(1.0),
                dash: None,
            };
            let around = shown.inset(-line.width / 2.0);
            canvas.stroke(&Path::rect(around), line, self.theme.edge());
        }
        self.paint_bars(canvas);
        canvas.restore();
        if let Some(at) = self.session.annotator.pulled_to() {
            let PixelSize { width, height } = self.session.annotator.output_size();
            let (across, down) = self.session.annotator.output_scale();
            let [across, down] = [across, down].map(|scale| (scale * 100.0).round());
            let mut said = format!("{width} × {height}   {across}%");
            if !self.session.annotator.stretch().is_none() {
                said = format!("{width} × {height}   {across} × {down}%");
            }
            // Above the open sizes, which would cover it.
            let bottom = self.session.toolbar.popover_top();
            let bottom = bottom.map_or(self.area.bottom(), |top| top.min(self.area.bottom()));
            let pointer = Rect::new(at.x, at.y.min(bottom), 0.0, 0.0);
            let pointer = pointer.inset(-self.theme.px(10.0));
            let room = Rect {
                height: bottom,
                ..self.surface
            };
            self.theme.hint(canvas, &said, pointer, pointer, room);
        }
        if self.zoom_until.is_some() && self.session.annotator.pulled_to().is_none() {
            let said = format!("{:.0}%", self.zoom() * 100.0);
            let bottom = self.session.toolbar.popover_top();
            let bottom = bottom.unwrap_or(self.area.bottom());
            let bar = Rect {
                y: bottom,
                height: self.surface.bottom() - bottom,
                ..self.surface
            };
            self.theme.hint(canvas, &said, bar, bar, self.surface);
        }
        self.session.paint_toolbar(canvas);
        self.title.paint(canvas);
    }

    fn event(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        let input = matches!(
            event,
            Event::PointerDown { .. } | Event::KeyDown { .. } | Event::Perform(_) | Event::Text(_)
        );
        if self.closing && input {
            return out;
        }
        self.touched |= input || matches!(event, Event::Scroll { .. } | Event::Pinch { .. });
        if input {
            self.title.withdraw(event, &mut out);
        }
        if matches!(event, Event::Focus(_)) {
            self.title.slip.ask();
        }
        let escape = matches!(
            event,
            Event::KeyDown {
                key: Key::Escape,
                ..
            }
        );
        match self.respond(event, text, &mut out) {
            Some(Ask::Output { output, close }) => {
                self.apply_all(text, &mut out);
                match (output, self.title.slip.status()) {
                    (Output::Upload, Some(Status::Refused(receipt))) if self.is_kept() => {
                        out.push(Effect::Command(Command::Reconnect(*receipt)));
                    }
                    _ => self.keep(Some(output), &mut out),
                }
                if close {
                    // With the keyboard until the copy is there: a paste before it finds nothing.
                    self.closing = true;
                }
            }
            Some(Ask::Close) if escape && self.title.dismiss(&mut out) => {}
            Some(Ask::Close) => out.extend(self.close(text)),
            Some(Ask::Zoom) => {
                self.session.finish(text, &mut out);
                let fits = (self.zoom() - self.fit).abs() < 1e-9;
                self.show_zoom(fits.then_some(1.0), &mut out);
            }
            Some(Ask::ZoomStep(closer)) => {
                self.session.finish(text, &mut out);
                // The shown percentage is a whole one.
                const SAME: f64 = 0.005;
                let now = self.zoom();
                let mut steps = ZOOM_STEPS.into_iter();
                let next = if closer {
                    steps.find(|step| *step > now + SAME)
                } else {
                    steps.rfind(|step| *step < now - SAME)
                };
                if let Some(next) = next {
                    let Rect {
                        x,
                        y,
                        width,
                        height,
                    } = self.area;
                    let middle = Point::new(x + width / 2.0, y + height / 2.0);
                    self.zoom_to(next, middle, &mut out);
                }
            }
            None => {}
        }
        self.serve_slip(&mut out);
        self.refresh(text, &mut out);
        if let Some(settings) = self.session.changed_settings() {
            out.push(Effect::Command(Command::Remember(settings)));
        }
        out
    }
}
