use std::path::PathBuf;

use crate::canvas::{Canvas, Color, Font, Path, Segment, Stroke, TextMeasure};
use crate::document::distance;
use crate::event::{Button, DRAG_THRESHOLD, Event, View};
use crate::geometry::{Point, Rect, Size};
use crate::surface::{Cursor, Effect, Surface};
use crate::widgets::Theme;

/// Logical.
pub const SIZE: Size = Size {
    width: 30.0 + OUT,
    height: 132.0,
};
const FONT: f64 = 12.0;
/// Under the pointer it comes out by this.
pub const OUT: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Pressed,
    /// It is waited for: `Ear::drag` answers.
    Pulled,
    Released,
    Ended {
        dropped: bool,
    },
}

pub struct Ear {
    view: View,
    left: bool,
    hovered: bool,
    pressed: Option<Point>,
    pulled: bool,
    /// Its window is cut along `rim`: it cannot come out.
    fixed: bool,
}

impl Ear {
    pub fn new() -> Self {
        Self {
            view: View::default(),
            left: false,
            hovered: false,
            pressed: None,
            pulled: false,
            fixed: false,
        }
    }

    pub fn fixed() -> Self {
        Self {
            fixed: true,
            ..Self::new()
        }
    }

    pub fn turn(&mut self, left: bool) -> Vec<Effect<Command>> {
        self.left = left;
        vec![self.redraw()]
    }

    /// The answer to `Command::Pulled`, unless the button was released meanwhile.
    pub fn drag(&mut self, file: PathBuf) -> Vec<Effect<Command>> {
        self.pressed = None;
        if std::mem::take(&mut self.pulled) {
            vec![Effect::StartDrag(vec![file])]
        } else {
            Vec::new()
        }
    }

    fn bounds(&self) -> Rect {
        Rect::new(0.0, 0.0, self.view.size.width, self.view.size.height)
    }

    fn redraw(&self) -> Effect<Command> {
        Effect::Redraw(self.bounds())
    }
}

/// Slanted shoulders that begin at the edge of the window and end at `out`; `view`: of the tab.
pub fn rim(view: View, left: bool, out: f64) -> Path {
    let Size { width, height } = view.size;
    let slope = (22.0 * view.scale).min(height / 3.0);
    let p = |x: f64, y: f64| Point::new(if left { width - x } else { x }, y);
    Path(vec![
        Segment::Move(p(0.0, 0.0)),
        Segment::Cubic(p(0.0, slope * 0.6), p(out, slope * 0.35), p(out, slope)),
        Segment::Line(p(out, height - slope)),
        Segment::Cubic(
            p(out, height - slope * 0.35),
            p(0.0, height - slope * 0.6),
            p(0.0, height),
        ),
    ])
}

impl Default for Ear {
    fn default() -> Self {
        Self::new()
    }
}

impl Surface for Ear {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let theme = Theme::new(self.view);
        let lively = self.hovered || self.pulled;
        let Size { width, height } = self.view.size;
        let out = if lively && !self.fixed {
            0.0
        } else {
            theme.px(OUT)
        };
        let reach = width - out;
        let outline = rim(self.view, self.left, reach - 1.0);
        let line = Stroke {
            width: 1.0,
            dash: None,
        };
        canvas.stroke(
            &outline,
            Stroke {
                width: 3.0 * theme.scale,
                dash: None,
            },
            Color::BLACK.with_alpha(24),
        );
        canvas.save();
        canvas.clip(&outline);
        theme.bar(canvas, self.bounds());
        canvas.stroke(
            &outline,
            Stroke {
                width: 3.0 * theme.scale,
                dash: None,
            },
            Color::WHITE.with_alpha(54),
        );
        canvas.restore();
        let ink = if lively {
            canvas.fill(&outline, theme.text.with_alpha(26));
            theme.text
        } else {
            theme.text.with_alpha(205)
        };

        canvas.stroke(&outline, line, theme.text.with_alpha(50));

        let middle = if self.left {
            width - reach / 2.0
        } else {
            reach / 2.0
        };
        for row in 0..3 {
            for column in [-1.0, 1.0] {
                let at = Rect::new(
                    middle + column * theme.px(2.5),
                    theme.px(28.0) + f64::from(row) * theme.px(5.0),
                    0.0,
                    0.0,
                );
                canvas.fill(&Path::ellipse(at.inset(-theme.px(1.25))), ink);
            }
        }
        let font = Font {
            size: FONT * self.view.scale,
            bold: false,
        };
        let text = "Drag me";
        let size = canvas.measure(text, font);
        let top = theme.px(48.0);
        let start = top + (height - theme.px(22.0) - top - size.width) / 2.0;
        canvas.save();
        canvas.turn(Point::new(middle + size.height / 2.0, start));
        canvas.text(text, font, Point::default(), ink, None);
        canvas.restore();
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let was_hovered = self.hovered;
        let mut out = Vec::new();
        match *event {
            Event::View(view) => self.view = view,
            Event::PointerMove { at, .. } => {
                self.hovered = self.bounds().contains(at);
                out.push(Effect::Cursor(Cursor::Move));
                let threshold = DRAG_THRESHOLD * self.view.scale;
                let far = |from| distance(from, at) >= threshold;
                if !self.pulled && self.pressed.is_some_and(far) {
                    self.pulled = true;
                    out.push(Effect::Command(Command::Pulled));
                }
            }
            Event::PointerDown {
                at,
                button: Button::Primary,
                ..
            } => {
                self.pressed = Some(at);
                out.push(Effect::Command(Command::Pressed));
            }
            Event::PointerUp {
                button: Button::Primary,
                ..
            } => {
                self.pulled = false;
                if self.pressed.take().is_some() {
                    out.push(Effect::Command(Command::Released));
                }
            }
            Event::PointerLeave => self.hovered = false,
            Event::DragEnd { dropped } => {
                self.hovered = false;
                out.push(Effect::Command(Command::Ended { dropped }));
            }
            _ => {}
        }
        if was_hovered != self.hovered {
            out.push(self.redraw());
        }
        out
    }
}
