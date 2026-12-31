//! The chosen area on the live screen, until Record: where it is, and the windows on it.

use super::{CORNERS, Command, MIN_SIDE, beside, bold, outline, pill, red, write_bold};
use crate::canvas::{Canvas, Color, Path, TextMeasure};
use crate::event::{Button as PointerButton, Event, Key, View};
use crate::geometry::{PixelRect, PixelSize, Point, Rect, Size};
use crate::keymap::Platform;
use crate::settings::{FRAME_RATES, Format, Recording};
use crate::surface::{Cursor, Effect, Plate, Plates, Surface};
use crate::widgets::{Button, Dropdown, Face, Theme, Toggle};

/// Logical. How far inside the area its border can still be grabbed, and along it a corner.
const REACH: f64 = 6.0;
const CORNER: f64 = 16.0;
const GAP: f64 = 8.0;
const ROW: f64 = 31.0;
const BORDER: f64 = 5.0;
const GREY: Color = Color::rgb(0x5E, 0x5E, 0x63);
const LIGHT_GREY: Color = Color::rgb(0x86, 0x86, 0x8B);

/// -1, 0, 1: left or top, middle, right or bottom. Both 0: the area moves.
type Side = (i8, i8);

#[derive(Clone, Copy, Debug)]
struct Grab {
    side: Side,
    from: Point,
    area: PixelRect,
}

/// In pixels of the display.
#[derive(Clone, Copy, Debug)]
pub struct Setup {
    platform: Platform,
    display: PixelSize,
    /// Without what the system keeps for itself.
    visible: PixelRect,
    scale: f64,
    area: PixelRect,
    grab: Option<Grab>,
    options: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Places {
    pub frame: PixelRect,
    pub controls: [PixelRect; 4],
    pub options: Option<PixelRect>,
}

impl Setup {
    /// `area` lies on the display.
    pub fn new(
        platform: Platform,
        area: PixelRect,
        display: PixelSize,
        visible: PixelRect,
        scale: f64,
    ) -> Self {
        Self {
            platform,
            display,
            visible,
            scale,
            area,
            grab: None,
            options: false,
        }
    }

    pub fn area(&self) -> PixelRect {
        self.area
    }

    /// Top, bottom, left, right.
    pub fn border(&self) -> [PixelRect; 4] {
        let display = PixelRect {
            x: 0,
            y: 0,
            width: self.display.width,
            height: self.display.height,
        };
        outline(self.area, display, self.scale, BORDER)
    }

    pub fn places(&self) -> Places {
        let px = |logical: f64| (logical * self.scale).round();
        let [top, bottom, ..] = self.border().map(Rect::from);
        let frame = Rect::new(top.x, top.y, top.width, bottom.bottom() - top.y);
        let area = Rect::from(self.area);
        let visible = Rect::from(self.visible);
        let room = Rect::from_corners(
            Point::new(area.x.max(visible.x), area.y.max(visible.y)),
            Point::new(
                area.right().min(visible.right()),
                area.bottom().min(visible.bottom()),
            ),
        );
        let sizes = Part::ALL.map(Part::size);
        let [close, record, gear, size] = sizes.map(|size| (px(size.width), px(size.height)));
        let gap = px(GAP);
        let group = record.0 + gap + gear.0;
        let fits = room.width >= (close.0 + size.0).max(group) + 3.0 * gap
            && room.height >= record.1 + 2.0 * (size.1 + 2.0 * gap);
        let controls = if fits {
            let left = (room.x + (room.width - group) / 2.0).round();
            let top = (room.y + (room.height - record.1) / 2.0).round();
            [
                Rect::new(room.x + gap, room.y + gap, close.0, close.1),
                Rect::new(left, top, record.0, record.1),
                Rect::new(left + record.0 + gap, top, gear.0, gear.1),
                Rect::new(room.right() - gap - size.0, room.y + gap, size.0, size.1),
            ]
        } else {
            let all = Size {
                width: sizes.iter().map(|size| size.width).sum::<f64>() + 3.0 * GAP,
                height: Part::Record.size().height,
            };
            let row = Rect::from(beside(self.area, self.visible, self.scale, all));
            let mut x = row.x;
            [close, record, gear, size].map(|(width, height)| {
                let y = row.y + ((row.height - height) / 2.0).round();
                let place = Rect::new(x, y, width, height);
                x += width + gap;
                place
            })
        };
        let options = self.options.then(|| {
            let [_, record, gear, _] = controls;
            let shown = Options::size(self.platform);
            let (width, height) = (px(shown.width), px(shown.height));
            let below = Rect::new(gear.right() - width, gear.bottom() + gap, width, height);
            let inside = fits && below.x >= room.x + gap && below.bottom() <= room.bottom() - gap;
            if inside {
                return PixelRect::covering(below);
            }
            let row = Rect::new(record.x, record.y, gear.right() - record.x, record.height);
            let row = PixelRect::covering(row);
            // It must not cover Record: outside the area, else over its border.
            let outside = beside(self.area, self.visible, self.scale, shown);
            let out = Rect::from(outside);
            if fits && (out.y >= area.bottom() || out.bottom() <= area.y) {
                outside
            } else {
                beside(row, self.visible, self.scale, shown)
            }
        });
        Places {
            frame: PixelRect::covering(frame),
            controls: controls.map(PixelRect::covering),
            options,
        }
    }

    fn side_at(&self, at: Point) -> Side {
        let side = |at: f64, start: f64, length: f64, reach: f64| {
            let reach = (reach * self.scale).min(length / 4.0);
            if at < start + reach {
                -1
            } else {
                i8::from(at >= start + length - reach)
            }
        };
        let area = Rect::from(self.area);
        let sides = |reach| {
            (
                side(at.x, area.x, area.width, reach),
                side(at.y, area.y, area.height, reach),
            )
        };
        let near = sides(REACH);
        let corner = sides(CORNER);
        if near != (0, 0) && corner.0 != 0 && corner.1 != 0 {
            corner
        } else {
            near
        }
    }

    /// The pointer is at `at` while the border or the inside is held; it may be off the display.
    /// `centred`: the opposite side goes the other way.
    pub fn follow(&mut self, at: Point, centred: bool) -> bool {
        let Some(Grab { side, from, area }) = self.grab else {
            return false;
        };
        let drag = |side: i8, start: i32, length: u32, limit: u32, by: f64| {
            let (start, end) = (i64::from(start), i64::from(start) + i64::from(length));
            let (by, limit, least) = (by.round() as i64, i64::from(limit), i64::from(MIN_SIDE));
            if centred && side != 0 {
                let most = start.min(limit - end);
                let by = (by * i64::from(side))
                    .max((least - end + start) / 2)
                    .min(most);
                return ((start - by) as i32, (end - start + 2 * by) as u32);
            }
            let (start, end) = match side {
                -1 => ((start + by).min(end - least).max(0), end),
                1 => (start, (end + by).max(start + least).min(limit)),
                _ => (start, end),
            };
            (start as i32, (end - start) as u32)
        };
        let (dx, dy) = (at.x - from.x, at.y - from.y);
        if side == (0, 0) {
            self.area = area;
            return self.shift(dx.round() as i32, dy.round() as i32);
        }
        (self.area.x, self.area.width) = drag(side.0, area.x, area.width, self.display.width, dx);
        (self.area.y, self.area.height) =
            drag(side.1, area.y, area.height, self.display.height, dy);
        true
    }

    fn shift(&mut self, dx: i32, dy: i32) -> bool {
        let slide = |start: i32, by: i32, length: u32, limit: u32| {
            start.saturating_add(by).clamp(0, (limit - length) as i32)
        };
        self.area.x = slide(self.area.x, dx, self.area.width, self.display.width);
        self.area.y = slide(self.area.y, dy, self.area.height, self.display.height);
        true
    }

    /// `true`: the windows have to follow.
    pub fn apply(&mut self, command: &Command) -> bool {
        match *command {
            Command::Grab(at) => {
                self.grab = Some(Grab {
                    side: self.side_at(at),
                    from: at,
                    area: self.area,
                });
                std::mem::take(&mut self.options)
            }
            Command::Release => {
                self.grab = None;
                false
            }
            Command::Nudge(dx, dy) => self.shift(dx, dy),
            Command::Expand => {
                self.area = PixelRect {
                    x: 0,
                    y: 0,
                    width: self.display.width,
                    height: self.display.height,
                };
                true
            }
            Command::Options => {
                self.options = !self.options;
                true
            }
            _ => false,
        }
    }
}

/// Of every window on the area. `options`: they are open.
fn key(event: &Event, options: bool) -> Option<Command> {
    // `Alt` during a drag, whichever of the windows has the keyboard.
    if let Event::Modifiers(modifiers) = event {
        return Some(Command::Follow {
            centred: modifiers.alt,
        });
    }
    let Event::KeyDown {
        key,
        modifiers,
        repeat,
        ..
    } = *event
    else {
        return None;
    };
    if modifiers.control || modifiers.alt || modifiers.meta {
        return None;
    }
    let step = if modifiers.shift { 10 } else { 1 };
    match key {
        Key::ArrowLeft => Some(Command::Nudge(-step, 0)),
        Key::ArrowRight => Some(Command::Nudge(step, 0)),
        Key::ArrowUp => Some(Command::Nudge(0, -step)),
        Key::ArrowDown => Some(Command::Nudge(0, step)),
        Key::Enter | Key::NumpadEnter if !repeat => Some(Command::Record),
        Key::Escape if !repeat && options => Some(Command::Options),
        Key::Escape if !repeat => Some(Command::Close),
        _ => None,
    }
}

/// The area and its border: moves by its inside, resizes by its border.
pub struct Frame {
    setup: Setup,
    held: bool,
}

impl Frame {
    pub const SHADE: Color = Color::BLACK.with_alpha(64);
    pub const BORDER: Color = Color::WHITE;

    pub fn new(setup: Setup) -> Self {
        Self { setup, held: false }
    }

    pub fn show(&mut self, setup: &Setup) -> Vec<Effect<Command>> {
        self.setup = *setup;
        let frame = setup.places().frame;
        vec![Effect::Redraw(frame.size().into())]
    }

    /// Without a canvas of its own (Windows).
    pub fn cursor(setup: &Setup, at: Point) -> Cursor {
        match setup.side_at(at) {
            (0, 0) => Cursor::Move,
            (_, 0) => Cursor::ResizeHorizontal,
            (0, _) => Cursor::ResizeVertical,
            (x, y) if x == y => Cursor::ResizeFalling,
            _ => Cursor::ResizeRising,
        }
    }
}

impl Surface for Frame {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        for plate in self.plates().into_iter().flat_map(|plates| plates.flat) {
            plate.paint(canvas);
        }
    }

    fn plates(&self) -> Option<Plates> {
        let origin = self.setup.places().frame;
        let own = |place: PixelRect| {
            let (x, y) = (place.x - origin.x, place.y - origin.y);
            Rect::from(PixelRect { x, y, ..place })
        };
        let mut flat = vec![Plate::Fill(own(self.setup.area), Self::SHADE)];
        let sides = self.setup.border();
        flat.extend(sides.map(|side| Plate::Fill(own(side), Self::BORDER)));
        // On a white page.
        let edge = Color::BLACK.with_alpha(90);
        flat.push(Plate::Border(origin.size().into(), 1.0, edge));
        Some(Plates {
            flat,
            painted: None,
        })
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let origin = self.setup.places().frame;
        let on_display =
            |at: Point| Point::new(at.x + f64::from(origin.x), at.y + f64::from(origin.y));
        match *event {
            // The window moves under the pointer: `at` can be of where it was.
            Event::PointerMove { modifiers, .. } if self.held => {
                vec![Effect::Command(Command::Follow {
                    centred: modifiers.alt,
                })]
            }
            Event::PointerMove { at, .. } => {
                vec![Effect::Cursor(Self::cursor(&self.setup, on_display(at)))]
            }
            Event::PointerDown {
                at,
                button: PointerButton::Primary,
                ..
            } => {
                self.held = true;
                vec![Effect::Command(Command::Grab(on_display(at)))]
            }
            Event::PointerUp {
                button: PointerButton::Primary,
                ..
            } if self.held => {
                self.held = false;
                vec![Effect::Command(Command::Release)]
            }
            _ => {
                let asked = key(event, self.setup.options);
                asked.map(Effect::Command).into_iter().collect()
            }
        }
    }
}

fn lines(strokes: &[&[(f64, f64)]]) -> Path {
    let line = |points: &&[(f64, f64)]| {
        let points: Vec<_> = points.iter().map(|&(x, y)| Point::new(x, y)).collect();
        Path::polyline(&points).0
    };
    Path(strokes.iter().flat_map(line).collect())
}

fn gear() -> Path {
    const TEETH: usize = 8;
    let at = |radius: f64, turn: f64| {
        let angle = turn * std::f64::consts::TAU / TEETH as f64;
        Point::new(8.0 + radius * angle.cos(), 8.0 + radius * angle.sin())
    };
    let tooth = |index: usize| {
        let turn = index as f64;
        [(5.0, -0.3), (7.0, -0.18), (7.0, 0.18), (5.0, 0.3)].map(|(r, by)| at(r, turn + by))
    };
    let points: Vec<_> = (0..TEETH).flat_map(tooth).collect();
    let mut gear = Path::polygon(&points);
    gear.0
        .extend(Path::ellipse(Rect::new(8.0, 8.0, 0.0, 0.0).inset(-2.2)).0);
    gear
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Close,
    Record,
    Gear,
    Size,
}

impl Part {
    const ALL: [Self; 4] = [Self::Close, Self::Record, Self::Gear, Self::Size];

    /// Logical.
    fn size(self) -> Size {
        let (width, height) = match self {
            Self::Close => (32.0, 32.0),
            Self::Record => (120.0, 40.0),
            Self::Gear => (40.0, 40.0),
            Self::Size => (176.0, 36.0),
        };
        Size { width, height }
    }
}

pub struct Controls {
    part: Part,
    platform: Platform,
    view: View,
    theme: Theme,
    bounds: Rect,
    button: Button,
    size: PixelSize,
    options: bool,
}

impl Controls {
    pub fn all(platform: Platform, setup: &Setup) -> [Self; 4] {
        Part::ALL.map(|part| {
            let icon = match part {
                Part::Close => lines(&[&[(4.0, 4.0), (12.0, 12.0)], &[(12.0, 4.0), (4.0, 12.0)]]),
                Part::Record => Path::default(),
                Part::Gear => gear(),
                Part::Size => lines(&[
                    &[(2.5, 6.0), (2.5, 2.5), (6.0, 2.5)],
                    &[(10.0, 2.5), (13.5, 2.5), (13.5, 6.0)],
                    &[(13.5, 10.0), (13.5, 13.5), (10.0, 13.5)],
                    &[(6.0, 13.5), (2.5, 13.5), (2.5, 10.0)],
                ]),
            };
            Self {
                part,
                platform,
                view: View::default(),
                theme: Theme::new(View::default()),
                bounds: Rect::default(),
                button: Button::new(Face::Icon(icon)),
                size: setup.area.size(),
                options: setup.options,
            }
        })
    }

    /// On Windows, for the whole area.
    pub fn takes_keyboard(&self) -> bool {
        self.part == Part::Size
    }

    fn command(&self) -> Command {
        match self.part {
            Part::Close => Command::Close,
            Part::Record => Command::Record,
            Part::Gear => Command::Options,
            Part::Size => Command::Expand,
        }
    }

    pub fn show(&mut self, setup: &Setup) -> Vec<Effect<Command>> {
        self.options = setup.options;
        self.size = setup.area.size();
        vec![Effect::Redraw(self.bounds)]
    }

    fn lay_out(&mut self) {
        let px = |logical| self.theme.px(logical);
        if self.part != Part::Size {
            self.button.control.rect = self.bounds;
            return;
        }
        let pad = px(4.0);
        let side = self.bounds.height - 2.0 * pad;
        self.button.control.rect = Rect::new(self.bounds.width - pad - side, pad, side, side);
    }
}

impl Surface for Controls {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let mut theme = self.theme;
        let colour = match self.part {
            Part::Close | Part::Size => theme.panel,
            Part::Record => red(self.view.dark),
            Part::Gear if self.options => LIGHT_GREY,
            Part::Gear => GREY,
        };
        let radius = match self.part {
            Part::Close => pill(self.platform, &theme, self.bounds),
            _ => theme.px(CORNERS),
        };
        if self.part == Part::Gear {
            theme.text = Color::WHITE;
        }
        theme.raised(canvas, self.bounds.inset(0.5), radius, colour);
        canvas.save();
        canvas.clip(&Path::rounded_rect(self.bounds, radius));
        self.button.paint(canvas, &theme);
        canvas.restore();
        let middle = self.bounds.height / 2.0;
        if self.part == Part::Record {
            let width = bold(&theme, canvas, "Record").width;
            let left = (self.bounds.width - width) / 2.0;
            write_bold(&theme, canvas, "Record", left, middle, Color::WHITE);
        }
        if self.part == Part::Size {
            let size = format!("{} × {}", self.size.width, self.size.height);
            let width = theme.measure(canvas, &size).width;
            let left = (self.button.control.rect.x - width) / 2.0;
            theme.text(canvas, &size, left, middle, theme.text);
        }
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        if let Event::View(view) = *event {
            self.view = view;
            self.theme = Theme::new(view);
            self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
            self.lay_out();
            return vec![Effect::Redraw(self.bounds)];
        }
        let mut out = Vec::new();
        if self.button.event(event, &mut out) {
            out.push(Effect::Command(self.command()));
        }
        out.extend(key(event, self.options).map(Effect::Command));
        out
    }
}

pub struct Options {
    labels: Vec<&'static str>,
    settings: Recording,
    /// Turned on by its switch; `None`: the machine has none.
    microphone: Option<String>,
    view: View,
    theme: Theme,
    bounds: Rect,
    formats: [Button; 2],
    rate: Dropdown,
    switches: [Toggle; 3],
    more: Button,
}

const LABELS: [&str; 6] = [
    "Format",
    "Frame rate",
    "System sound",
    "Microphone",
    "Highlight clicks",
    "More Settings…",
];

/// Nothing shows clicks on Linux.
fn labels(platform: Platform) -> Vec<&'static str> {
    let shown = |label: &&str| platform != Platform::Linux || *label != "Highlight clicks";
    LABELS.into_iter().filter(shown).collect()
}

impl Options {
    /// Logical.
    pub fn size(platform: Platform) -> Size {
        Size {
            width: 264.0,
            height: labels(platform).len() as f64 * ROW + 16.0,
        }
    }

    /// `microphone` is the device its switch turns on.
    pub fn new(platform: Platform, settings: Recording, microphone: Option<String>) -> Self {
        let button = |text: &str| Button::new(Face::Quiet(text.into()));
        let rates = FRAME_RATES.map(|rate| rate.to_string()).to_vec();
        let mut options = Self {
            labels: labels(platform),
            settings,
            microphone,
            view: View::default(),
            theme: Theme::new(View::default()),
            bounds: Rect::default(),
            formats: ["MP4", "GIF"].map(button),
            rate: Dropdown::new(rates, 0),
            switches: Default::default(),
            more: Button::new(Face::Icon(Path::default())),
        };
        options.mark();
        options
    }

    fn mark(&mut self) {
        let settings = &self.settings;
        let mp4 = settings.format == Format::Mp4;
        let [as_mp4, as_gif] = &mut self.formats;
        (as_mp4.selected, as_gif.selected) = (mp4, !mp4);
        let rate = FRAME_RATES.iter().position(|r| *r == settings.frame_rate);
        self.rate.chosen = rate.unwrap_or_default();
        self.rate.control.enabled = mp4;
        let [sound, microphone, clicks] = &mut self.switches;
        sound.on = mp4 && settings.system_sound;
        sound.control.enabled = mp4;
        microphone.on = mp4 && settings.microphone.is_some();
        microphone.control.enabled =
            mp4 && (settings.microphone.is_some() || self.microphone.is_some());
        clicks.on = settings.click_highlight;
    }

    fn middle(&self, row: usize) -> f64 {
        self.theme.px(8.0 + ROW * (row as f64 + 0.5))
    }

    fn lay_out(&mut self, text: &dyn TextMeasure) {
        let theme = self.theme;
        let right = self.bounds.width - theme.px(12.0);
        let place = |middle: f64, right: f64, width: f64, height: f64| {
            Rect::new(
                right - width,
                (middle - height / 2.0).round(),
                width,
                height,
            )
        };
        let height = theme.px(26.0);
        let last = self.labels.len() - 1;
        let middles: Vec<_> = (0..=last).map(|row| self.middle(row)).collect();
        let mut end = right;
        for button in self.formats.iter_mut().rev() {
            let width = button.width(&theme, text);
            button.control.rect = place(middles[0], end, width, height);
            end -= width;
        }
        self.rate.control.rect = place(middles[1], right, theme.px(76.0), height);
        let (width, tall) = (theme.px(Toggle::SIZE.width), theme.px(Toggle::SIZE.height));
        for (toggle, middle) in self.switches.iter_mut().zip(&middles[2..last]) {
            toggle.control.rect = place(*middle, right, width, tall);
        }
        let side = theme.px(6.0);
        let whole = self.bounds.width - 2.0 * side;
        self.more.control.rect = place(middles[last], self.bounds.width - side, whole, height);
    }
}

impl Surface for Options {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let theme = self.theme;
        let radius = theme.px(CORNERS);
        theme.raised(canvas, self.bounds.inset(0.5), radius, theme.panel);
        self.more.paint(canvas, &theme);
        for (row, label) in self.labels.iter().enumerate() {
            let left = theme.px(12.0);
            theme.text(canvas, label, left, self.middle(row), theme.text);
        }
        theme.group(
            canvas,
            crate::document::union(self.formats[0].control.rect, self.formats[1].control.rect),
        );
        for button in &self.formats {
            button.paint(canvas, &theme);
        }
        self.rate.paint(canvas, &theme);
        for toggle in &self.switches[..self.labels.len() - 3] {
            toggle.paint(canvas, &theme);
        }
    }

    fn event(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Command>> {
        if let Event::View(view) = *event {
            self.view = view;
            self.theme = Theme::new(view);
            self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
            self.lay_out(text);
            return vec![Effect::Redraw(self.bounds)];
        }
        let mut out = Vec::new();
        let before = self.settings.clone();
        for (button, format) in self.formats.iter_mut().zip([Format::Mp4, Format::Gif]) {
            if button.event(event, &mut out) {
                self.settings.format = format;
            }
        }
        if self.rate.event(event, &mut out) {
            self.settings.frame_rate = FRAME_RATES[self.rate.chosen];
        }
        let [sound, microphone, clicks] = &mut self.switches;
        if sound.event(event, &mut out) {
            self.settings.system_sound = sound.on;
        }
        if microphone.event(event, &mut out) {
            self.settings.microphone = self.microphone.clone().filter(|_| microphone.on);
        }
        if clicks.event(event, &mut out) {
            self.settings.click_highlight = clicks.on;
        }
        if self.settings != before {
            self.mark();
            out.push(Effect::Redraw(self.bounds));
            out.push(Effect::Command(Command::Change(self.settings.clone())));
        }
        if self.more.event(event, &mut out) {
            out.push(Effect::Command(Command::OpenSettings));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::recording::RecordingCanvas;
    use crate::event::Modifiers;
    use crate::recorder::Plan;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PixelRect {
        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    fn setup(area: PixelRect, scale: f64) -> Setup {
        let display = PixelSize {
            width: 2000,
            height: 1200,
        };
        Setup::new(Platform::Mac, area, display, rect(0, 50, 2000, 1100), scale)
    }

    /// Of the frame: what it asks for, done, with the pointer of the display.
    fn drag(setup: &mut Setup, from: Point, to: Point) -> Vec<Command> {
        let mut frame = Frame::new(*setup);
        let origin = Rect::from(setup.places().frame);
        let (at, button) = (
            Point::new(from.x - origin.x, from.y - origin.y),
            PointerButton::Primary,
        );
        let modifiers = Modifiers::default();
        let events = [
            Event::PointerDown {
                at,
                button,
                clicks: 1,
                modifiers,
            },
            // Where the window was: only the pointer of the display counts.
            Event::PointerMove { at, modifiers },
            Event::PointerUp {
                at,
                button,
                modifiers,
            },
        ];
        let mut asked = Vec::new();
        for event in events {
            for effect in frame.event(&event, &RecordingCanvas::default()) {
                let Effect::Command(command) = effect else {
                    continue;
                };
                let moved = match command {
                    Command::Follow { centred } => setup.follow(to, centred),
                    _ => setup.apply(&command),
                };
                if moved {
                    frame.show(setup);
                }
                asked.push(command);
            }
        }
        asked
    }

    #[test]
    fn what_is_recorded_is_where_the_area_was_moved_to_at_both_densities() {
        for scale in [1.0, 2.0] {
            let mut setup = setup(rect(300, 200, 600, 400), scale);
            let asked = drag(
                &mut setup,
                Point::new(500.0, 400.0),
                Point::new(613.0, 431.0),
            );
            assert!(!asked.contains(&Command::Record));
            setup.apply(&Command::Nudge(-10, 1));
            let moved = rect(403, 232, 600, 400);
            let plan = Plan::new(setup.area(), scale, &Recording::default());
            assert_eq!(plan.area, moved);
            // The border is around it, never on it.
            let inside = Rect::from(moved);
            for side in setup.border().map(Rect::from) {
                assert!(
                    side.right() <= inside.x
                        || side.x >= inside.right()
                        || side.bottom() <= inside.y
                        || side.y >= inside.bottom()
                );
            }
        }
    }
}
