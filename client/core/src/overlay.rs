//! Area selection over the frozen frame of one monitor. The shell opens one per monitor and closes
//! all of them when one closes.

use std::cell::Cell;
use std::rc::Rc;

use crate::canvas::{Canvas, Color, Image, Path, Sampling, Stroke, TextMeasure};
use crate::document::{Document, distance, in_points, whole};
use crate::editor::{Ask, Output, Session};
use crate::event::{Button, DRAG_THRESHOLD, Event, Key, Modifiers, View};
use crate::geometry::{PixelRect, PixelSize, Point, Rect, Size};
use crate::keymap::{Keymap, Platform, Scope};
use crate::recorder::Edge;
use crate::surface::{Cursor, Effect, Plate, Plates, Surface, Window};
use crate::toolbar::Dock;
use crate::tools::{Tool, ToolSettings};
use crate::widgets::Theme;

const SHADE: Color = Color::BLACK.with_alpha(110);

const LOUPE_PIXELS: u32 = 15;
const LOUPE_ZOOM: f64 = 8.0;
const LOUPE_GAP: f64 = 20.0;
const LOUPE_TEXT: f64 = 22.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// The user chose `area`, in pixels of the frame.
    Commit {
        area: PixelRect,
        window: Option<usize>,
    },
    /// Take the area captured last, which may be on another monitor.
    PreviousArea,
    /// The user annotates here: `rest` the other monitors.
    Annotating,
    /// The annotated `area` of the frame.
    Finish {
        area: PixelRect,
        drawn: Drawn,
        output: Output,
    },
    Remember([ToolSettings; 2]),
    /// The pointer is here, and the keyboard is not.
    TakeKeyboard,
    MovePointer(Point),
}

/// Goes on in the Editor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drawn {
    /// In pixels of its area.
    pub document: Document,
    pub tool: Tool,
    /// Its output size is final.
    pub sized: bool,
}

#[derive(Clone, Copy)]
pub struct WindowTarget {
    pub bounds: PixelRect,
    pub area: PixelRect,
    pub id: usize,
}

fn window_at(windows: &[WindowTarget], at: Point) -> Option<WindowTarget> {
    windows
        .iter()
        .copied()
        .find(|window| Rect::from(window.bounds).contains(at))
}

enum Mode {
    Commit,
    Annotate(ToolSettings),
    Annotating(Box<Session>),
    Resting,
}

struct Drag {
    from: Point,
    moved: bool,
}

pub struct Overlay {
    frame: Image,
    /// Front to back.
    windows: Vec<WindowTarget>,
    platform: Platform,
    keymap: Rc<Keymap>,
    mode: Mode,
    records: bool,
    in_points: bool,
    view: View,
    theme: Theme,
    focused: bool,
    /// Held since before the overlays opened: not meant for them. One for all monitors.
    stale: Rc<Cell<Modifiers>>,
    modifiers: Modifiers,
    /// `None`: on another monitor.
    pointer: Option<Point>,
    /// Exact position after an arrow key; the system reports it rounded.
    nudged: Option<Point>,
    drag: Option<Drag>,
    space: bool,
}

impl Overlay {
    /// `annotate`: the chosen area is annotated in place, with these settings. `windows` are front
    /// to back; `held`, shared by the overlays of all monitors, starts as the
    /// modifiers down now.
    pub fn new(
        frame: Image,
        windows: Vec<WindowTarget>,
        platform: Platform,
        keymap: Rc<Keymap>,
        held: Rc<Cell<Modifiers>>,
        pointer: Option<Point>,
        annotate: Option<ToolSettings>,
    ) -> Self {
        let view = View {
            size: as_size(frame.size),
            scale: 1.0,
            dark: true,
        };
        Self {
            frame,
            windows,
            platform,
            keymap,
            mode: annotate.map_or(Mode::Commit, Mode::Annotate),
            records: false,
            in_points: false,
            view,
            theme: Theme::new(view),
            focused: false,
            stale: held,
            modifiers: Modifiers::default(),
            pointer,
            nudged: None,
            drag: None,
            space: false,
        }
    }

    pub fn annotates(&self) -> bool {
        !matches!(self.mode, Mode::Commit)
    }

    pub fn switch(&mut self, annotate: Option<ToolSettings>) {
        if matches!(self.mode, Mode::Commit | Mode::Annotate(_)) {
            self.mode = annotate.map_or(Mode::Commit, Mode::Annotate);
        }
    }

    /// Another monitor is annotated: only `Esc` still works here.
    pub fn rest(&mut self) -> Vec<Effect<Command>> {
        self.mode = Mode::Resting;
        self.drag = None;
        let cursor = Effect::Cursor(Cursor::Arrow);
        vec![cursor, Effect::Redraw(self.frame.size.into())]
    }

    /// Starts annotating `area`; an area outside the monitor is ignored.
    pub fn annotate(&mut self, area: PixelRect, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let area = area.within(self.frame.size);
        let Mode::Annotate(settings) = &self.mode else {
            return Vec::new();
        };
        if area.width == 0 || area.height == 0 {
            return Vec::new();
        }
        let document = Document {
            crop: (area != whole(self.frame.size)).then_some(area),
            output_size: in_points(area.size(), self.part()),
            ..Document::default()
        };
        let mut session = Session::new(
            self.platform,
            self.keymap.clone(),
            self.frame.clone(),
            self.view.scale,
            document,
            settings.clone(),
        );
        session.set_view(self.view);
        session.annotator.crop_resizable = true;
        let view = Rect::from(self.frame.size);
        session.annotator.place(view, self.view.scale);
        let mut out = vec![
            Effect::Command(Command::Annotating),
            Effect::Redraw(view),
            Effect::Cursor(Cursor::Crosshair),
        ];
        if !self.focused {
            out.push(Effect::Command(Command::TakeKeyboard));
        }
        session.show(Dock::Beside(area.into()), false, text, &mut out);
        self.drag = None;
        self.mode = Mode::Annotating(Box::new(session));
        out
    }

    fn choose(
        &mut self,
        area: PixelRect,
        window: Option<usize>,
        text: &dyn TextMeasure,
    ) -> Vec<Effect<Command>> {
        if self.annotates() {
            self.annotate(area, text)
        } else {
            vec![Effect::Command(Command::Commit { area, window })]
        }
    }

    fn work(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut event = event.clone();
        if let Event::PointerMove { modifiers, .. }
        | Event::PointerDown { modifiers, .. }
        | Event::PointerUp { modifiers, .. }
        | Event::KeyDown { modifiers, .. }
        | Event::Modifiers(modifiers) = &mut event
        {
            self.set_modifiers(*modifiers);
            *modifiers = self.modifiers;
        }
        let mut out = Vec::new();
        match event {
            Event::Focus(focused) => self.focused = focused,
            Event::PointerMove { .. } if !self.focused => {
                out.push(Effect::Command(Command::TakeKeyboard));
            }
            _ => {}
        }
        let frame = whole(self.frame.size);
        let Mode::Annotating(session) = &mut self.mode else {
            return out;
        };
        match session.event(&event, text, &mut out) {
            Some(Ask::Output { output, .. }) => {
                let mut document = session.finish(text, &mut out).clone();
                let area = document.crop.take().unwrap_or(frame);
                for annotation in &mut document.annotations {
                    let shape = &mut annotation.shape;
                    shape.translate(-f64::from(area.x), -f64::from(area.y));
                }
                let tool = session.annotator.chosen;
                out.push(Effect::Command(Command::Finish {
                    area,
                    drawn: Drawn {
                        document,
                        tool,
                        sized: self.in_points,
                    },
                    output,
                }));
            }
            Some(Ask::Close) => out.push(Effect::Close),
            Some(Ask::Zoom | Ask::ZoomStep(_)) | None => {}
        }
        let dock = Dock::Beside(session.annotator.crop().into());
        session.show(dock, false, text, &mut out);
        if let Some(settings) = session.changed_settings() {
            out.push(Effect::Command(Command::Remember(settings)));
        }
        out
    }

    fn set_modifiers(&mut self, now: Modifiers) {
        let mut stale = self.stale.get();
        let fresh = |stale: &mut bool, now: bool| {
            *stale &= now;
            now && !*stale
        };
        self.modifiers = Modifiers {
            shift: fresh(&mut stale.shift, now.shift),
            control: fresh(&mut stale.control, now.control),
            alt: fresh(&mut stale.alt, now.alt),
            meta: fresh(&mut stale.meta, now.meta),
        };
        self.stale.set(stale);
    }

    fn move_to(&mut self, at: Point) {
        let at = match self.nudged {
            Some(exact) if distance(exact, at) < self.theme.scale => exact,
            _ => {
                self.nudged = None;
                at
            }
        };
        if let (Some(drag), Some(old)) = (&mut self.drag, self.pointer) {
            if self.space {
                drag.from.x += at.x - old.x;
                drag.from.y += at.y - old.y;
            }
            drag.moved |= distance(drag.from, at) >= DRAG_THRESHOLD * self.theme.scale;
        }
        self.pointer = Some(at);
    }

    fn nudge(&mut self, dx: f64, dy: f64) -> Option<Effect<Command>> {
        let at = self.pointer?;
        let step = if self.modifiers.shift { 10.0 } else { 1.0 } * self.part();
        let limit = |value: f64, length: u32| value.clamp(0.0, f64::from(length) - 1.0);
        let to = Point::new(
            limit(at.x.floor() + dx * step, self.frame.size.width),
            limit(at.y.floor() + dy * step, self.frame.size.height),
        );
        self.nudged = Some(to);
        self.move_to(to);
        if let Some(drag) = &mut self.drag {
            drag.moved = true;
        }
        Some(Effect::Command(Command::MovePointer(to)))
    }

    /// Pixels for one of the output. Recordings have a scale of their own.
    fn part(&self) -> f64 {
        match self.in_points && !self.records {
            true => self.view.scale.floor().max(1.0),
            false => 1.0,
        }
    }

    fn area(&self) -> Option<PixelRect> {
        self.target().map(|(area, _)| area)
    }

    fn target(&self) -> Option<(PixelRect, Option<usize>)> {
        let at = self.pointer?;
        if let Some(drag) = self.drag.as_ref().filter(|drag| drag.moved) {
            // In whole pixels of the output: else thin lines would spread over two of them.
            let part = self.part();
            let cell = |at: Point| Point::new(at.x / part, at.y / part);
            let part = part as u32;
            let cells = PixelSize {
                width: self.frame.size.width / part,
                height: self.frame.size.height / part,
            };
            let area = dragged(cell(drag.from), cell(at), self.modifiers, cells);
            let area = PixelRect {
                x: area.x * part as i32,
                y: area.y * part as i32,
                width: area.width * part,
                height: area.height * part,
            };
            return Some((area, None));
        }
        Some(window_at(&self.windows, at).map_or_else(
            || (whole(self.frame.size), None),
            |window| (window.area, Some(window.id)),
        ))
    }

    /// The pointer, what it selects and the loupe beside it.
    fn aim(&self) -> Option<(Point, PixelRect, Rect)> {
        let shown = !matches!(self.mode, Mode::Resting | Mode::Annotating(_));
        let at = self.pointer.filter(|_| shown)?;
        Some((at, self.area()?, self.loupe()?))
    }

    fn loupe(&self) -> Option<Rect> {
        let at = self.pointer?;
        let px = |logical| self.theme.px(logical);
        let side = px(f64::from(LOUPE_PIXELS) * LOUPE_ZOOM);
        let (height, gap) = (side + px(LOUPE_TEXT), px(LOUPE_GAP));
        let place = |at: f64, length: f64, limit: u32| {
            let after = at + gap;
            if after + length <= f64::from(limit) {
                after.round()
            } else {
                (at - gap - length).round()
            }
        };
        Some(Rect::new(
            place(at.x, side, self.frame.size.width),
            place(at.y, height, self.frame.size.height),
            side,
            height,
        ))
    }

    fn key(&mut self, event: &Event, key: Key, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let held = self.modifiers;
        let fixed = !(held.control || held.alt && self.drag.is_none() || held.meta);
        let nudge = match key {
            Key::Escape => return vec![Effect::Close],
            Key::Space => {
                self.space = true;
                return Vec::new();
            }
            Key::ArrowLeft if fixed => self.nudge(-1.0, 0.0),
            Key::ArrowRight if fixed => self.nudge(1.0, 0.0),
            Key::ArrowUp if fixed => self.nudge(0.0, -1.0),
            Key::ArrowDown if fixed => self.nudge(0.0, 1.0),
            _ => {
                let &Event::KeyDown {
                    key, repeat, sign, ..
                } = event
                else {
                    return Vec::new();
                };
                let fresh = Event::KeyDown {
                    key,
                    repeat,
                    modifiers: self.modifiers,
                    sign,
                };
                let action = self.keymap.lookup(&fresh, Some(Scope::Select));
                return match action.map(|action| action.id) {
                    Some("select.previousArea") => {
                        vec![Effect::Command(Command::PreviousArea)]
                    }
                    Some("select.wholeMonitor") => self.choose(whole(self.frame.size), None, text),
                    _ => Vec::new(),
                };
            }
        };
        nudge.into_iter().collect()
    }

    fn respond(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        match *event {
            Event::PointerMove { at, modifiers } => {
                self.set_modifiers(modifiers);
                self.move_to(at);
                if !self.focused && self.drag.is_none() {
                    return vec![Effect::Command(Command::TakeKeyboard)];
                }
            }
            Event::PointerDown {
                button: Button::Secondary,
                ..
            } => return vec![Effect::Close],
            Event::PointerDown {
                at,
                button: Button::Primary,
                modifiers,
                ..
            } => {
                self.set_modifiers(modifiers);
                // The secondary click of macOS.
                if self.platform == Platform::Mac && self.modifiers.control {
                    return vec![Effect::Close];
                }
                self.move_to(at);
                self.drag = self.pointer.map(|from| Drag { from, moved: false });
            }
            Event::PointerUp {
                at,
                button: Button::Primary,
                modifiers,
            } if self.drag.is_some() => {
                self.set_modifiers(modifiers);
                self.move_to(at);
                let target = self.target();
                self.drag = None;
                if let Some((area, window)) = target {
                    return self.choose(area, window, text);
                }
            }
            Event::PointerLeave if self.drag.is_none() => self.pointer = None,
            Event::KeyDown { key, modifiers, .. } => {
                self.set_modifiers(modifiers);
                return self.key(event, key, text);
            }
            Event::KeyUp {
                key: Key::Space, ..
            } => self.space = false,
            Event::Modifiers(modifiers) => self.set_modifiers(modifiers),
            Event::Focus(focused) => {
                self.focused = focused;
                if !focused {
                    self.space = false;
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn paint_loupe(&self, canvas: &mut dyn Canvas, at: Point, area: PixelRect, loupe: Rect) {
        let theme = &self.theme;
        let zoom = theme.px(LOUPE_ZOOM);
        let line = Stroke {
            width: theme.px(1.0),
            dash: None,
        };
        canvas.save();
        canvas.clip(&Path::rounded_rect(loupe, theme.px(6.0)));
        canvas.fill(&Path::rect(loupe), theme.background);
        let picture = Rect::new(loupe.x, loupe.y, loupe.width, loupe.width);
        canvas.image(&self.around(at), picture, Sampling::Nearest);
        let middle = f64::from(LOUPE_PIXELS / 2) * zoom;
        let pixel = Rect::new(picture.x + middle, picture.y + middle, zoom, zoom);
        canvas.stroke(&Path::rect(pixel.inset(-line.width)), line, Color::BLACK);
        canvas.stroke(&Path::rect(pixel), line, Color::WHITE);
        canvas.restore();

        let left = loupe.x + theme.px(8.0);
        let row = picture.bottom() + theme.px(11.0);
        let output = in_points(area.size(), self.part());
        let PixelSize { width, height } = output.unwrap_or(area.size());
        let size = format!("{width} × {height}");
        theme.text(canvas, &size, left, row, theme.text);
        canvas.stroke(
            &Path::rounded_rect(loupe, theme.px(6.0)),
            line,
            Color::WHITE.with_alpha(90),
        );
    }

    /// The pixels under the loupe; black outside the monitor.
    fn around(&self, at: Point) -> Image {
        let size = self.frame.size;
        let half = i64::from(LOUPE_PIXELS / 2);
        let (left, top) = (at.x.floor() as i64 - half, at.y.floor() as i64 - half);
        let side = i64::from(LOUPE_PIXELS);
        let mut pixels = Vec::with_capacity((side * side * 4) as usize);
        for y in top..top + side {
            for x in left..left + side {
                if (0..size.width.into()).contains(&x) && (0..size.height.into()).contains(&y) {
                    let start = (y * i64::from(size.width) + x) as usize * 4;
                    pixels.extend_from_slice(&self.frame.pixels[start..start + 4]);
                } else {
                    pixels.extend([0, 0, 0, 255]);
                }
            }
        }
        let side = PixelSize {
            width: LOUPE_PIXELS,
            height: LOUPE_PIXELS,
        };
        Image::new(side, pixels)
    }
}

fn as_size(size: PixelSize) -> Size {
    Size {
        width: size.width.into(),
        height: size.height.into(),
    }
}

/// The pixels under `from` and `to` and all between them, inside the monitor. `Alt`: as many on the
/// other sides of the pixel under `from`.
fn dragged(from: Point, to: Point, held: Modifiers, frame: PixelSize) -> PixelRect {
    let axis = |from: f64, to: f64, limit: u32| {
        let last = f64::from(limit) - 1.0;
        (
            from.floor().clamp(0.0, last),
            to.floor().clamp(0.0, last),
            last,
        )
    };
    let (fx, mut tx, last_x) = axis(from.x, to.x, frame.width);
    let (fy, mut ty, last_y) = axis(from.y, to.y, frame.height);
    if held.alt {
        let room = |from: f64, last: f64| from.min(last - from);
        let (mut x, mut y) = ((tx - fx).abs(), (ty - fy).abs());
        if held.shift {
            x = x.max(y).min(room(fy, last_y));
            y = x.min(room(fx, last_x));
        }
        let (x, y) = (x.min(room(fx, last_x)), y.min(room(fy, last_y)));
        return PixelRect {
            x: (fx - x) as i32,
            y: (fy - y) as i32,
            width: 2 * x as u32 + 1,
            height: 2 * y as u32 + 1,
        };
    }
    if held.shift {
        let room = |from: f64, to: f64, last: f64| if to < from { from } else { last - from };
        let side = (tx - fx)
            .abs()
            .max((ty - fy).abs())
            .min(room(fx, tx, last_x))
            .min(room(fy, ty, last_y));
        let end = |from: f64, to: f64| if to < from { from - side } else { from + side };
        (tx, ty) = (end(fx, tx), end(fy, ty));
    }
    let area = Rect::from_corners(Point::new(fx, fy), Point::new(tx, ty));
    PixelRect {
        x: area.x as i32,
        y: area.y as i32,
        width: area.width as u32 + 1,
        height: area.height as u32 + 1,
    }
}

impl Surface for Overlay {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        if let Mode::Annotating(session) = &mut self.mode {
            session.paint(canvas);
            return session.paint_toolbar(canvas);
        }
        for plate in self.plates().into_iter().flat_map(|plates| plates.flat) {
            plate.paint(canvas);
        }
        self.paint_over(canvas);
    }

    fn plates(&self) -> Option<Plates> {
        if matches!(self.mode, Mode::Annotating(_)) {
            return None;
        }
        let frame = Rect::from(self.frame.size);
        let mut flat = vec![Plate::Image(self.frame.clone())];
        let Some((_, area, loupe)) = self.aim() else {
            flat.push(Plate::Fill(frame, SHADE));
            return Some(Plates {
                flat,
                painted: None,
            });
        };
        let area = Rect::from(area);
        let shade = frame.around(area).map(|side| Plate::Fill(side, SHADE));
        flat.extend(shade);
        let colour = if self.records {
            Edge::COLOUR
        } else {
            self.theme.accent
        };
        flat.push(Plate::Border(area, self.theme.px(1.0), colour));
        Some(Plates {
            flat,
            // Half of its edge is outside.
            painted: Some(loupe.inset(-self.theme.px(1.0))),
        })
    }

    fn paint_over(&mut self, canvas: &mut dyn Canvas) {
        if let Some((at, area, loupe)) = self.aim() {
            self.paint_loupe(canvas, at, area, loupe);
        }
    }

    fn event(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        if let Event::View(view) = *event {
            // The monitor changed: the frame does not fit it any more.
            if view.size != as_size(self.frame.size) {
                return vec![Effect::Close];
            }
            self.view = View { dark: true, ..view };
            self.theme = Theme::new(self.view);
            if let Mode::Annotating(session) = &mut self.mode {
                session.set_view(self.view);
            } else {
                return vec![Effect::Cursor(Cursor::Crosshair)];
            }
        }
        match self.mode {
            Mode::Commit | Mode::Annotate(_) => {}
            Mode::Annotating(_) => return self.work(event, text),
            Mode::Resting => {
                let escapes = matches!(
                    event,
                    Event::KeyDown {
                        key: Key::Escape,
                        ..
                    }
                );
                return escapes.then_some(Effect::Close).into_iter().collect();
            }
        }
        let before = (self.pointer, self.area(), self.loupe());
        let mut effects = self.respond(event, text);
        let after = (self.pointer, self.area(), self.loupe());
        if before != after {
            let mut dirty = vec![before.2, after.2];
            // As large as the monitor over a maximized window: not for every move.
            if before.1 != after.1 {
                dirty.extend([before.1, after.1].map(|area| area.map(Rect::from)));
            }
            let border = -self.theme.px(2.0);
            let redraw = |rect: Rect| Effect::Redraw(rect.inset(border));
            effects.extend(dirty.into_iter().flatten().map(redraw));
        }
        effects
    }
}

#[cfg(test)]
mod tests;

/// The overlays of all monitors, one of them on each `D`.
pub struct Selection<D, H> {
    monitors: Vec<(D, H)>,
    annotates: Cell<bool>,
    annotated: Cell<Option<D>>,
    pub links: Cell<bool>,
    records: Cell<bool>,
}

impl<D: Copy + PartialEq, H: Window<Overlay>> Selection<D, H> {
    /// `annotates`: a chosen area is annotated, not taken.
    pub fn new(annotates: bool) -> Self {
        Self {
            monitors: Vec::new(),
            annotates: Cell::new(annotates),
            annotated: Cell::new(None),
            links: Cell::new(false),
            records: Cell::new(false),
        }
    }

    /// Of an area that is not annotated.
    pub fn output(&self) -> Output {
        if self.links.get() {
            Output::Upload
        } else {
            Output::Copy
        }
    }

    pub fn add(&mut self, on: D, overlay: H) {
        self.monitors.push((on, overlay));
    }

    pub fn annotates(&self) -> bool {
        self.annotates.get()
    }

    pub fn switch(&self, annotate: Option<&ToolSettings>) {
        if self.annotated.get().is_some() {
            return;
        }
        self.annotates.set(annotate.is_some());
        for (_, overlay) in &self.monitors {
            overlay.update(|overlay| {
                overlay.switch(annotate.cloned());
                Vec::new()
            });
        }
    }

    pub fn record(&self, records: bool) {
        self.records.set(records);
        for (_, overlay) in &self.monitors {
            overlay.update(|overlay| {
                overlay.records = records;
                vec![Effect::Redraw(overlay.frame.size.into())]
            });
        }
    }

    /// Screenshots are given out at their size in points, and the overlays show that.
    pub fn in_points(&self, on: bool) {
        for (_, overlay) in &self.monitors {
            overlay.update(|overlay| {
                overlay.in_points = on;
                Vec::new()
            });
        }
    }

    pub fn records(&self) -> bool {
        self.records.get()
    }

    /// Only the monitor `on` still takes input.
    pub fn rest(&self, on: D) {
        self.annotated.set(Some(on));
        for (_, overlay) in self.monitors.iter().filter(|(other, _)| *other != on) {
            overlay.update(Overlay::rest);
        }
    }

    pub fn get(&self, on: D) -> Option<H> {
        let mut monitors = self.monitors.iter();
        let (_, overlay) = monitors.find(|(monitor, _)| *monitor == on)?;
        Some(overlay.clone())
    }

    pub fn annotated(&self) -> Option<H> {
        self.get(self.annotated.get()?)
    }

    pub fn close(&self) {
        for (_, overlay) in &self.monitors {
            overlay.close();
        }
    }
}

/// `Esc` pressed while another window may have the keyboard.
pub fn escape(overlay: &impl Window<Overlay>, text: &dyn TextMeasure) {
    let escape = Event::KeyDown {
        key: Key::Escape,
        repeat: false,
        modifiers: Modifiers::default(),
        sign: None,
    };
    overlay.update(|overlay| overlay.event(&escape, text));
}
