//! Painted controls. The caller sets `Control::rect`, passes every event to every widget and
//! repaints what the effects name.

use std::sync::LazyLock;

use crate::canvas::{Canvas, Color, Font, Image, Path, Sampling, Segment, Stroke, TextMeasure};
use crate::event::{Button as PointerButton, Event, Key, Modifiers, View};
use crate::geometry::{PixelSize, Point, Rect, Size, Transform};
use crate::surface::{Effect, Menu};

#[derive(Default)]
pub struct Scroll {
    offset: f64,
}

impl Scroll {
    pub fn offset(&self) -> f64 {
        self.offset
    }

    pub fn set(&mut self, offset: f64, content: f64, view: f64) -> bool {
        let next = offset.clamp(0.0, (content - view).max(0.0));
        std::mem::replace(&mut self.offset, next) != next
    }

    pub fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme, view: Rect, content: f64) {
        if content <= view.height || view.height <= 0.0 {
            return;
        }
        let height = (view.height * view.height / content)
            .max(theme.px(18.0))
            .min(view.height);
        let y = view.y + (view.height - height) * (self.offset / (content - view.height));
        let thumb = Rect::new(view.right() - theme.px(3.0), y, theme.px(3.0), height);
        canvas.fill(&Path::rounded_rect(thumb, theme.px(2.0)), theme.track);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub scale: f64,
    pub background: Color,
    pub panel: Color,
    /// Around a picture smaller than its window; it may have a shadow of its own.
    pub backing: Color,
    pub text: Color,
    pub secondary: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub(crate) dark: bool,
    track: Color,
}

impl Theme {
    pub const CONTROL_HEIGHT: f64 = 28.0;
    pub const HINT: f64 = 24.0;
    const RADIUS: f64 = 7.0;
    const PADDING: f64 = 10.0;
    /// The lines before a text, with the gap.
    const MARK: f64 = 20.0;
    pub(crate) const TEXT: Font = Font {
        size: 12.5,
        bold: false,
    };

    pub fn new(view: View) -> Self {
        let scale = view.scale;
        if view.dark {
            let ink = Color::WHITE;
            Self {
                scale,
                background: Color::rgb(0x1C, 0x1C, 0x1E),
                panel: Color::rgb(0x28, 0x28, 0x2B),
                backing: Color::rgb(0x3A, 0x3A, 0x3F),
                text: Color::rgb(0xF2, 0xF2, 0xF4),
                secondary: Color::rgb(0xBC, 0xBD, 0xC4),
                accent: Color::rgb(0x29, 0x67, 0xD6),
                on_accent: Color::WHITE,
                dark: true,
                track: ink.with_alpha(56),
            }
        } else {
            let ink = Color::BLACK;
            Self {
                scale,
                background: Color::rgb(0xF7, 0xF7, 0xF8),
                panel: Color::WHITE,
                backing: Color::rgb(0xE6, 0xE6, 0xEA),
                text: Color::rgb(0x1C, 0x1C, 0x1E),
                secondary: Color::rgb(0x58, 0x59, 0x60),
                accent: Color::rgb(0x21, 0x62, 0xD3),
                on_accent: Color::WHITE,
                dark: false,
                track: ink.with_alpha(56),
            }
        }
    }

    /// Whole physical pixels for a logical length.
    pub fn px(&self, logical: f64) -> f64 {
        (logical * self.scale).round()
    }

    pub fn measure(&self, measure: &dyn TextMeasure, text: &str) -> Size {
        let size = measure.measure(text, Self::TEXT);
        Size {
            width: size.width * self.scale,
            height: size.height * self.scale,
        }
    }

    pub fn text(&self, canvas: &mut dyn Canvas, text: &str, left: f64, middle: f64, color: Color) {
        let size = self.measure(canvas, text);
        self.line(canvas, text, size, left, middle, color);
    }

    fn line(
        &self,
        canvas: &mut dyn Canvas,
        text: &str,
        size: Size,
        left: f64,
        middle: f64,
        color: Color,
    ) {
        let at = Point::new(left.round(), (middle - size.height / 2.0).round());
        // Scaled by the canvas: the system font spaces a doubled size for a headline.
        canvas.save();
        canvas.transform(Transform {
            scale_x: self.scale,
            scale_y: self.scale,
            dx: at.x,
            dy: at.y,
        });
        canvas.text(text, Self::TEXT, Point::default(), color, None);
        canvas.restore();
    }

    pub fn edge(&self) -> Color {
        self.text.with_alpha(28)
    }

    /// The accent as text.
    pub fn lit(&self) -> Color {
        if self.dark {
            Color::rgb(130, 174, 255)
        } else {
            self.accent
        }
    }

    pub fn warning(&self) -> Color {
        if self.dark {
            Color::rgb(255, 193, 100)
        } else {
            Color::rgb(146, 74, 0)
        }
    }

    pub fn failure(&self) -> Color {
        if self.dark {
            Color::rgb(255, 133, 129)
        } else {
            Color::rgb(175, 42, 42)
        }
    }

    pub fn kept(&self) -> Color {
        if self.dark {
            Color::rgb(88, 206, 116)
        } else {
            Color::rgb(30, 138, 60)
        }
    }

    pub fn float(&self, canvas: &mut dyn Canvas, area: Rect) {
        self.raised(canvas, area, self.px(10.0), self.panel);
    }

    pub fn hint(&self, canvas: &mut dyn Canvas, text: &str, of: Rect, bar: Rect, surface: Rect) {
        let (height, padding, gap) = (self.px(Self::HINT), self.px(8.0), self.px(6.0));
        let width = self.measure(canvas, text).width + 2.0 * padding;
        let below = bar.bottom() + gap;
        let y = if below + height <= surface.bottom() {
            below
        } else {
            bar.y - gap - height
        };
        let end = surface.right() - gap - width;
        let x = (of.x + (of.width - width) / 2.0).min(end).max(gap);
        let bubble = Rect::new(x.round(), y, width, height);
        self.raised(canvas, bubble, self.px(7.0), Color::rgb(40, 40, 44));
        let left = bubble.x + padding;
        self.text(canvas, text, left, y + height / 2.0, Color::WHITE);
    }

    pub fn bar_top(&self) -> Color {
        if self.dark {
            Color::rgb(50, 51, 55)
        } else {
            Color::rgb(247, 248, 251)
        }
    }

    pub(crate) fn bar(&self, canvas: &mut dyn Canvas, area: Rect) {
        fn gradient([blue, green, red]: [u8; 3], steps: u8) -> Image {
            let pixels = (0..=steps)
                .flat_map(|i| [blue - i, green - i, red - i, 255])
                .collect();
            Image::new(
                PixelSize {
                    width: 1,
                    height: u32::from(steps) + 1,
                },
                pixels,
            )
        }
        static LIGHT: LazyLock<Image> = LazyLock::new(|| gradient([251, 248, 247], 17));
        static DARK: LazyLock<Image> = LazyLock::new(|| gradient([55, 51, 50], 11));
        canvas.image(
            if self.dark { &DARK } else { &LIGHT },
            area,
            Sampling::Smooth,
        );
        canvas.fill(
            &Path::rect(Rect {
                height: 1.0,
                ..area
            }),
            Color::WHITE.with_alpha(if self.dark { 24 } else { 170 }),
        );
    }

    pub(crate) fn group(&self, canvas: &mut dyn Canvas, rect: Rect) {
        let face = if self.dark {
            Color::rgb(65, 65, 70)
        } else {
            Color::rgb(253, 253, 254)
        };
        self.raised(canvas, rect, self.px(8.0), face);
    }

    pub(crate) fn raised(&self, canvas: &mut dyn Canvas, rect: Rect, radius: f64, color: Color) {
        let shadow = Rect {
            y: rect.y + self.scale,
            ..rect
        };
        canvas.fill(
            &Path::rounded_rect(shadow.inset(-self.scale), radius + self.scale),
            Color::BLACK.with_alpha(if self.dark { 24 } else { 10 }),
        );
        canvas.fill(
            &Path::rounded_rect(shadow, radius),
            Color::BLACK.with_alpha(if self.dark { 68 } else { 26 }),
        );
        let shape = Path::rounded_rect(rect, radius);
        canvas.fill(&shape, color);
        let top = rect.y + 0.5;
        if rect.width > radius * 2.0 {
            canvas.stroke(
                &Path::polyline(&[
                    Point::new(rect.x + radius, top),
                    Point::new(rect.right() - radius, top),
                ]),
                Stroke {
                    width: 1.0,
                    dash: None,
                },
                Color::WHITE.with_alpha(55),
            );
        }
        canvas.stroke(
            &shape,
            Stroke {
                width: 1.0,
                dash: None,
            },
            if self.dark {
                Color::WHITE.with_alpha(34)
            } else {
                Color::BLACK.with_alpha(32)
            },
        );
    }

    fn face(
        &self,
        canvas: &mut dyn Canvas,
        control: &Control,
        face: Option<&Face>,
        selected: bool,
    ) -> Color {
        let rect = control.rect;
        let radius = self.px(Self::RADIUS);
        let shape = || Path::rounded_rect(rect, radius);
        let primary = matches!(face, Some(Face::Primary(_)));
        let mut ink = self.text;
        let lit = matches!(face, Some(Face::Lit(_)));
        if primary {
            ink = self.on_accent;
        } else if lit {
            ink = self.lit();
        } else if matches!(face, Some(Face::Danger(_))) && control.hovered {
            ink = self.failure();
        } else if let Some(Face::Alarm(_, color)) = face {
            ink = *color;
        } else if selected {
            ink = if self.dark {
                Color::rgb(244, 249, 255)
            } else {
                Color::rgb(13, 79, 177)
            };
        }
        if selected {
            let shape = shape();
            canvas.fill(&shape, Color::BLACK.with_alpha(44));
            let inside = Rect {
                y: rect.y + self.scale,
                height: rect.height - self.scale,
                ..rect
            };
            canvas.fill(
                &Path::rounded_rect(inside, radius),
                if self.dark {
                    Color::rgb(38, 99, 185)
                } else {
                    Color::rgb(207, 227, 255)
                },
            );
            canvas.stroke(
                &shape,
                Stroke {
                    width: 1.0,
                    dash: None,
                },
                ink.with_alpha(80),
            );
        } else if !matches!(
            face,
            Some(
                Face::Icon(_)
                    | Face::Danger(_)
                    | Face::Quiet(_)
                    | Face::Alarm(..)
                    | Face::Lit(_)
                    | Face::Marked(..)
            )
        ) {
            let face = if primary {
                self.accent
            } else if self.dark {
                Color::rgb(66, 66, 71)
            } else {
                Color::WHITE
            };
            if control.enabled && !control.pressed {
                self.raised(canvas, rect, radius, face);
            } else {
                canvas.fill(&shape(), self.for_state(control, face));
            }
        }
        if control.enabled && (control.hovered || control.pressed) {
            let overlay = if control.pressed {
                Color::BLACK.with_alpha(48)
            } else if primary {
                Color::BLACK.with_alpha(20)
            } else {
                self.text.with_alpha(21)
            };
            canvas.fill(&shape(), overlay);
        }
        if lit {
            let line = Stroke {
                width: self.px(1.0),
                dash: None,
            };
            let rim = Path::rounded_rect(rect.inset(line.width / 2.0), radius);
            canvas.stroke(&rim, line, ink.with_alpha(170));
        }
        self.for_state(control, ink)
    }

    fn for_state(&self, control: &Control, color: Color) -> Color {
        if control.enabled {
            color
        } else {
            color.with_alpha((u16::from(color.a) * 2 / 5) as u8)
        }
    }

    fn ring(&self, canvas: &mut dyn Canvas, control: &Control, radius: f64) {
        if control.focused {
            let gap = self.px(2.0);
            let ring = Path::rounded_rect(control.rect.inset(-gap), radius + gap);
            let stroke = Stroke {
                width: self.px(2.0),
                dash: None,
            };
            canvas.stroke(&ring, stroke, self.accent.with_alpha(170));
        }
    }
}

#[derive(Clone, Debug)]
pub struct Control {
    pub rect: Rect,
    pub enabled: bool,
    hovered: bool,
    pressed: bool,
    focused: bool,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            enabled: true,
            hovered: false,
            pressed: false,
            focused: false,
        }
    }
}

impl Control {
    pub fn is_hovered(&self) -> bool {
        self.hovered
    }

    pub fn redraw<C>(&self) -> Effect<C> {
        const RING: f64 = 12.0;
        Effect::Redraw(self.rect.inset(-RING))
    }

    /// `true`: clicked, or activated with `Space`.
    fn event<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) -> bool {
        let before = (self.hovered, self.pressed);
        let mut activated = false;
        match *event {
            Event::PointerMove { at, .. } => self.hovered = self.rect.contains(at),
            Event::PointerDown {
                at,
                button: PointerButton::Primary,
                ..
            } => {
                self.hovered = self.rect.contains(at);
                self.pressed = self.hovered && self.enabled;
            }
            Event::PointerUp {
                at,
                button: PointerButton::Primary,
                ..
            } => {
                self.hovered = self.rect.contains(at);
                activated = self.pressed && self.hovered && self.enabled;
                self.pressed = false;
            }
            Event::PointerLeave => self.hovered = false,
            Event::Focus(false) => self.pressed = false,
            Event::KeyDown {
                key: Key::Space,
                repeat: false,
                modifiers,
                ..
            } if modifiers == Modifiers::default() => activated = self.focused && self.enabled,
            _ => {}
        }
        if before != (self.hovered, self.pressed) {
            out.push(self.redraw());
        }
        activated
    }
}

/// `Tab` and `Shift+Tab` walk the enabled controls in the given order; a click takes the focus
/// away. A surface whose keys mean something else (overlay) does not call it.
pub fn move_focus<C>(event: &Event, controls: &mut [&mut Control], out: &mut Vec<Effect<C>>) {
    let old = controls.iter().position(|control| control.focused);
    let new = match *event {
        Event::PointerDown { .. } => None,
        Event::KeyDown {
            key: Key::Tab,
            modifiers,
            ..
        } if !(modifiers.control || modifiers.alt || modifiers.meta) => {
            let count = controls.len();
            (1..=count)
                .map(|step| match (old, modifiers.shift) {
                    (Some(old), false) => (old + step) % count,
                    (Some(old), true) => (old + count - step) % count,
                    (None, false) => step - 1,
                    (None, true) => count - step,
                })
                .find(|index| controls[*index].enabled)
        }
        _ => return,
    };
    if new != old {
        for (index, focused) in [(old, false), (new, true)] {
            if let Some(index) = index {
                controls[index].focused = focused;
                out.push(controls[index].redraw());
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Face {
    Primary(String),
    Plain(String),
    Quiet(String),
    /// Quiet, in a colour of its own.
    Alarm(String, Color),
    /// Quiet, but has something new to give.
    Lit(String),
    /// Lines in a 16 × 16 box.
    Icon(Path),
    /// As `Icon`, for what takes something away: red under the pointer.
    Danger(Path),
    /// Quiet, after such lines.
    Marked(Path, String),
}

#[derive(Clone, Debug)]
pub struct Button {
    pub control: Control,
    pub face: Face,
    pub selected: bool,
}

impl Button {
    pub fn new(face: Face) -> Self {
        Self {
            control: Control::default(),
            face,
            selected: false,
        }
    }

    pub fn width(&self, theme: &Theme, measure: &dyn TextMeasure) -> f64 {
        match &self.face {
            Face::Primary(text)
            | Face::Plain(text)
            | Face::Quiet(text)
            | Face::Alarm(text, _)
            | Face::Lit(text) => {
                (theme.measure(measure, text).width + 2.0 * theme.px(Theme::PADDING)).ceil()
            }
            Face::Icon(_) | Face::Danger(_) => theme.px(Theme::CONTROL_HEIGHT),
            Face::Marked(_, text) => {
                let own = theme.measure(measure, text).width + theme.px(Theme::PADDING);
                (own + theme.px(Theme::MARK)).ceil()
            }
        }
    }

    /// `true`: activated.
    pub fn event<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) -> bool {
        self.control.event(event, out)
    }

    /// A primary one that fills from the left while its work is done.
    pub fn paint_filling(&self, canvas: &mut dyn Canvas, theme: &Theme, done: f64) {
        let rect = self.control.rect;
        let part = |of: u8| (f64::from(of) * 0.58) as u8;
        let Color { r, g, b, .. } = theme.accent;
        let ground = Theme {
            accent: Color::rgb(part(r), part(g), part(b)),
            ..*theme
        };
        let rest = Control {
            rect,
            ..Control::default()
        };
        self.paint_as(canvas, &ground, &rest);
        canvas.save();
        canvas.clip(&Path::rect(Rect {
            width: rect.width * done,
            ..rect
        }));
        self.paint_as(canvas, theme, &rest);
        canvas.restore();
    }

    pub fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme) {
        self.paint_as(canvas, theme, &self.control);
    }

    fn paint_as(&self, canvas: &mut dyn Canvas, theme: &Theme, control: &Control) {
        let rect = control.rect;
        let radius = theme.px(Theme::RADIUS);
        let ink = theme.face(canvas, control, Some(&self.face), self.selected);
        match &self.face {
            Face::Primary(text)
            | Face::Plain(text)
            | Face::Quiet(text)
            | Face::Alarm(text, _)
            | Face::Lit(text) => {
                let full = theme.measure(canvas, text).width;
                let room = rect.width - 2.0 * theme.px(Theme::PADDING / 2.0);
                let small = Theme {
                    scale: theme.scale * (room / full).clamp(0.5, 1.0),
                    ..*theme
                };
                let size = small.measure(canvas, text);
                let left = rect.x + (rect.width - size.width) / 2.0;
                small.line(canvas, text, size, left, rect.y + rect.height / 2.0, ink);
            }
            Face::Icon(lines) | Face::Danger(lines) => {
                let side = theme.px(16.0);
                let x = rect.x + ((rect.width - side) / 2.0).round();
                let y = rect.y + ((rect.height - side) / 2.0).round();
                paint_icon(canvas, lines, Rect::new(x, y, side, side), ink);
            }
            Face::Marked(lines, text) => {
                let (side, mark) = (theme.px(16.0), theme.px(Theme::MARK));
                let full = theme.measure(canvas, text).width;
                let room = rect.width - mark - 2.0 * theme.px(4.0);
                let small = Theme {
                    scale: theme.scale * (room / full).clamp(0.5, 1.0),
                    ..*theme
                };
                let size = small.measure(canvas, text);
                let left = rect.x + ((rect.width - mark - size.width) / 2.0).round();
                let middle = rect.y + rect.height / 2.0;
                let at = Rect::new(left, (middle - side / 2.0).round(), side, side);
                paint_icon(canvas, lines, at, ink);
                small.line(canvas, text, size, left + mark, middle, ink);
            }
        }
        theme.ring(canvas, control, radius);
    }
}

pub(crate) fn paint_icon(canvas: &mut dyn Canvas, lines: &Path, to: Rect, color: Color) {
    canvas.save();
    canvas.transform(Transform::map(Rect::new(0.0, 0.0, 16.0, 16.0), to));
    let stroke = Stroke {
        width: 1.5,
        dash: None,
    };
    canvas.stroke(lines, stroke, color);
    canvas.restore();
}

#[derive(Clone, Debug, Default)]
pub struct Toggle {
    pub control: Control,
    pub on: bool,
}

impl Toggle {
    /// Logical.
    pub const SIZE: Size = Size {
        width: 36.0,
        height: 20.0,
    };

    /// `true`: switched.
    pub fn event<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) -> bool {
        let switched = self.control.event(event, out);
        if switched {
            self.on = !self.on;
            out.push(self.control.redraw());
        }
        switched
    }

    pub fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme) {
        let control = &self.control;
        let rect = control.rect;
        let radius = rect.height / 2.0;
        let shape = Path::rounded_rect(rect, radius);
        let track = if self.on { theme.accent } else { theme.track };
        canvas.fill(&shape, theme.for_state(control, track));
        if control.enabled && (control.hovered || control.pressed) {
            canvas.fill(
                &shape,
                theme.text.with_alpha(if control.pressed { 44 } else { 20 }),
            );
        }
        let gap = theme.px(2.0);
        let side = rect.height - 2.0 * gap;
        let x = if self.on {
            rect.right() - gap - side
        } else {
            rect.x + gap
        };
        let knob = Rect::new(x, rect.y + gap, side, side);
        theme.raised(
            canvas,
            knob,
            side / 2.0,
            theme.for_state(control, Color::WHITE),
        );
        theme.ring(canvas, control, radius);
    }
}

#[derive(Clone, Debug, Default)]
pub struct Dropdown {
    pub control: Control,
    pub items: Vec<String>,
    pub chosen: usize,
    /// Shown while the first is chosen.
    pub name: Option<String>,
    /// As in `Menu`.
    pub lines: Vec<usize>,
    /// Chosen in the last group, which has a choice of its own.
    pub second: Option<usize>,
    open: bool,
}

impl Dropdown {
    pub fn new(items: Vec<String>, chosen: usize) -> Self {
        Self {
            items,
            chosen,
            ..Self::default()
        }
    }

    /// `true`: another item was chosen.
    pub fn event<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) -> bool {
        if self.open {
            let Event::Menu(picked) = *event else {
                self.control.event(event, out);
                return false;
            };
            self.open = false;
            out.push(self.control.redraw());
            let Some(picked) = picked else {
                return false;
            };
            let last = self.lines.last();
            let chosen = match &mut self.second {
                Some(second) if last.is_some_and(|last| picked >= *last) => second,
                _ => &mut self.chosen,
            };
            return std::mem::replace(chosen, picked) != picked;
        }
        let was_pressed = self.control.pressed;
        let by_space = self.control.event(event, out);
        let by_arrow = matches!(
            event,
            Event::KeyDown {
                key: Key::ArrowUp | Key::ArrowDown,
                ..
            }
        ) && self.control.focused
            && self.control.enabled;
        // On the press, as native pop-up buttons: press, move and release choose in one gesture.
        if by_space || by_arrow || self.control.pressed && !was_pressed {
            self.open = true;
            let rect = self.control.rect;
            out.push(Effect::Menu(Menu {
                at: Point::new(rect.x, rect.bottom() + rect.height / 7.0),
                items: self.items.clone(),
                checked: [self.chosen].into_iter().chain(self.second).collect(),
                lines: self.lines.clone(),
            }));
        }
        false
    }

    pub fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme) {
        let control = &self.control;
        let rect = control.rect;
        let radius = theme.px(Theme::RADIUS);
        theme.face(canvas, control, None, false);
        let middle = rect.y + rect.height / 2.0;
        let (padding, side) = (theme.px(Theme::PADDING), theme.px(16.0));
        let icon = Rect::new(
            rect.right() - theme.px(6.0) - side,
            (middle - side / 2.0).round(),
            side,
            side,
        );
        let name = self.name.as_ref().filter(|_| self.chosen == 0);
        if let Some(text) = name.or(self.items.get(self.chosen)) {
            let left = rect.x + padding;
            canvas.save();
            canvas.clip(&Path::rect(Rect::new(
                left,
                rect.y,
                icon.x - left,
                rect.height,
            )));
            let ink = theme.for_state(control, theme.text);
            theme.text(canvas, text, left, middle, ink);
            canvas.restore();
        }
        let p = Point::new;
        let chevrons = Path(vec![
            Segment::Move(p(5.0, 6.0)),
            Segment::Line(p(8.0, 3.0)),
            Segment::Line(p(11.0, 6.0)),
            Segment::Move(p(5.0, 10.0)),
            Segment::Line(p(8.0, 13.0)),
            Segment::Line(p(11.0, 10.0)),
        ]);
        let ink = theme.for_state(control, theme.secondary);
        paint_icon(canvas, &chevrons, icon, ink);
        theme.ring(canvas, control, radius);
    }
}

pub struct NumberField {
    button: Button,
    draft: Option<String>,
    range: std::ops::RangeInclusive<u16>,
    pub value: u16,
    /// There is no value yet: shown as `Default`.
    pub unset: bool,
}

impl NumberField {
    pub fn new(value: u16, range: std::ops::RangeInclusive<u16>) -> Self {
        Self {
            button: Button::new(Face::Plain(String::new())),
            draft: None,
            range,
            value,
            unset: false,
        }
    }

    pub fn control(&mut self) -> &mut Control {
        &mut self.button.control
    }

    pub fn paint(&mut self, canvas: &mut dyn Canvas, theme: &Theme) {
        if self.draft.is_none() {
            self.button.face = Face::Plain(if self.unset {
                "Default".into()
            } else {
                self.value.to_string()
            });
            self.button.paint(canvas, theme);
        }
    }

    pub fn editing(&self) -> bool {
        self.draft.is_some()
    }

    pub fn event<C>(
        &mut self,
        event: &Event,
        theme: &Theme,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Result<u16, String>> {
        let control = &self.button.control;
        if let Some(draft) = &mut self.draft {
            let commit = match event {
                Event::Text(text) => {
                    draft.clone_from(text);
                    return None;
                }
                Event::KeyDown {
                    key: Key::Enter | Key::NumpadEnter | Key::Tab,
                    ..
                } => true,
                Event::KeyDown {
                    key: Key::Escape, ..
                } => false,
                Event::PointerDown { at, .. } if !control.rect.contains(*at) => false,
                Event::Focus(false) => false,
                _ => return None,
            };
            let parsed = draft
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|n| self.range.contains(n));
            self.draft = None;
            out.push(Effect::EditText(None));
            out.push(control.redraw());
            return commit.then(|| {
                parsed.ok_or_else(|| {
                    format!(
                        "Enter a number from {} to {}.",
                        self.range.start(),
                        self.range.end()
                    )
                })
            });
        }
        if self.button.event(event, out) {
            let text = if self.unset {
                String::new()
            } else {
                self.value.to_string()
            };
            self.draft = Some(text.clone());
            let r = self.button.control.rect;
            let rect = Rect::new(
                r.x + theme.px(10.0),
                r.y + theme.px(5.0),
                r.width - theme.px(20.0),
                theme.px(18.0),
            );
            out.push(Effect::EditText(Some(crate::surface::TextField {
                rect,
                text,
                font: Font {
                    size: theme.px(13.0),
                    bold: false,
                },
                color: theme.text,
                multiline: false,
            })));
            out.push(self.button.control.redraw());
        }
        None
    }
}
