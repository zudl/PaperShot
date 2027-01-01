//! The menu of a surface: a list in a window of its own.

use papershot_core::canvas::{Canvas, Path, Segment, Stroke, TextMeasure};
use papershot_core::event::{Button, DRAG_THRESHOLD, Event, Key, View};
use papershot_core::geometry::{Point, Rect, Size};
use papershot_core::surface::{Effect, Menu, Surface};
use papershot_core::widgets::Theme;

/// Logical.
const ROW: f64 = 26.0;
const EDGE: f64 = 5.0;
const MARK: f64 = 24.0;
const GAP: f64 = 24.0;
/// The room of a line between two items.
const LINE: f64 = 9.0;

pub struct List {
    items: Vec<String>,
    checked: Vec<usize>,
    lines: Vec<usize>,
    chosen: Option<usize>,
    theme: Theme,
    bounds: Rect,
    /// The release of the press that opened it chooses only after a movement.
    first: Option<Point>,
    moved: bool,
}

pub struct Picked(pub Option<usize>);

fn parts(item: &str) -> (&str, &str) {
    item.split_once('\t').unwrap_or((item, ""))
}

impl List {
    pub fn new(menu: Menu) -> Self {
        Self {
            items: menu.items,
            checked: menu.checked,
            lines: menu.lines,
            chosen: None,
            theme: Theme::new(View::default()),
            bounds: Rect::default(),
            first: None,
            moved: false,
        }
    }

    pub fn size(&self, theme: &Theme, measure: &dyn TextMeasure) -> Size {
        let width = |item: &String| {
            let (name, shortcut) = parts(item);
            let mut width = theme.measure(measure, name).width;
            if !shortcut.is_empty() {
                width += theme.px(GAP) + theme.measure(measure, shortcut).width;
            }
            width
        };
        let widest = self.items.iter().map(width).fold(0.0, f64::max);
        Size {
            width: (widest + theme.px(MARK) + theme.px(EDGE) * 4.0).ceil(),
            height: theme.px(ROW) * self.items.len() as f64
                + theme.px(LINE) * self.lines.len() as f64
                + theme.px(EDGE) * 2.0,
        }
    }

    fn row(&self, index: usize) -> Rect {
        let edge = self.theme.px(EDGE);
        let height = self.theme.px(ROW);
        let lines = self.lines.iter().filter(|line| **line <= index).count();
        Rect::new(
            edge,
            edge + height * index as f64 + self.theme.px(LINE) * lines as f64,
            self.bounds.width - 2.0 * edge,
            height,
        )
    }

    fn at(&self, at: Point) -> Option<usize> {
        (0..self.items.len()).find(|index| self.row(*index).contains(at))
    }

    fn choose(&mut self, chosen: Option<usize>, out: &mut Vec<Effect<Picked>>) {
        if self.chosen != chosen {
            self.chosen = chosen;
            out.push(Effect::Redraw(self.bounds));
        }
    }
}

impl Surface for List {
    type Command = Picked;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let theme = self.theme;
        theme.float(canvas, self.bounds.inset(0.5));
        for (index, item) in self.items.iter().enumerate() {
            let row = self.row(index);
            let middle = row.y + row.height / 2.0;
            if self.lines.contains(&index) {
                let y = row.y - (theme.px(LINE) / 2.0).round();
                let line = Rect::new(row.x, y, row.width, theme.px(1.0));
                canvas.fill(&Path::rect(line), theme.edge());
            }
            let mut ink = theme.text;
            if self.chosen == Some(index) {
                canvas.fill(&Path::rounded_rect(row, theme.px(5.0)), theme.accent);
                ink = theme.on_accent;
            }
            if self.checked.contains(&index) {
                let point = |x: f64, y: f64| {
                    Point::new(row.x + theme.px(6.0) + theme.px(x), middle + theme.px(y))
                };
                let mark = Path(vec![
                    Segment::Move(point(1.0, 0.5)),
                    Segment::Line(point(4.0, 3.5)),
                    Segment::Line(point(10.0, -3.5)),
                ]);
                let width = 1.5 * theme.scale;
                canvas.stroke(&mark, Stroke { width, dash: None }, ink);
            }
            let (name, shortcut) = parts(item);
            theme.text(canvas, name, row.x + theme.px(MARK), middle, ink);
            if !shortcut.is_empty() {
                let left = row.right() - theme.px(EDGE) - theme.measure(canvas, shortcut).width;
                theme.text(canvas, shortcut, left, middle, ink.with_alpha(170));
            }
        }
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Picked>> {
        let mut out = Vec::new();
        let picked = |index| Effect::Command(Picked(index));
        match *event {
            Event::View(view) => {
                self.theme = Theme::new(view);
                self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
                out.push(Effect::Redraw(self.bounds));
            }
            Event::PointerMove { at, .. } => {
                let first = *self.first.get_or_insert(at);
                let far = self.theme.px(DRAG_THRESHOLD);
                self.moved |= (at.x - first.x).abs().max((at.y - first.y).abs()) >= far;
                self.choose(self.at(at), &mut out);
            }
            Event::PointerDown { at, .. } => {
                self.moved = true;
                if !self.bounds.contains(at) {
                    out.push(picked(None));
                }
            }
            Event::PointerUp {
                at,
                button: Button::Primary,
                ..
            } if self.moved => {
                if let Some(index) = self.at(at) {
                    out.push(picked(Some(index)));
                }
            }
            Event::KeyDown { key, .. } => {
                let last = self.items.len().saturating_sub(1);
                let from = self.chosen.or(self.checked.first().copied());
                match key {
                    Key::ArrowDown => {
                        let next = from.map_or(0, |at| at + 1);
                        self.choose(Some(next.min(last)), &mut out);
                    }
                    Key::ArrowUp => {
                        let next = from.unwrap_or(last + 1);
                        self.choose(Some(next.saturating_sub(1)), &mut out);
                    }
                    Key::Enter | Key::NumpadEnter | Key::Space => out.push(picked(self.chosen)),
                    Key::Escape | Key::Tab => out.push(picked(None)),
                    _ => {}
                }
            }
            _ => {}
        }
        out
    }
}
