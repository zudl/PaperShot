use super::{Annotator, GRIP_REACH, Wanted};
use crate::document::{Stretch, distance};
use crate::event::{Button, Event, Modifiers};
use crate::geometry::{PixelSize, Point, Rect};
use crate::surface::{Cursor, Effect};

/// Held by the pointer. In points of the surface: the picture changes under it.
pub(super) struct Pulled {
    at: Point,
    middle: Point,
    /// From the middle to the grip at the press; an axis without a length stays as it is.
    reach: Point,
    /// From the grip to the pointer at the press.
    slip: Point,
    from: PixelSize,
}

#[derive(Clone, Copy)]
pub(super) struct Grip {
    cursor: Cursor,
    pub at: Point,
}

pub(super) fn grips(frame: Rect, sides: bool) -> impl Iterator<Item = Grip> {
    let (left, top, right, bottom) = (frame.x, frame.y, frame.right(), frame.bottom());
    let (across, down) = ((left + right) / 2.0, (top + bottom) / 2.0);
    let all = [
        (Cursor::ResizeFalling, left, top),
        (Cursor::ResizeRising, right, top),
        (Cursor::ResizeFalling, right, bottom),
        (Cursor::ResizeRising, left, bottom),
        (Cursor::ResizeVertical, across, top),
        (Cursor::ResizeHorizontal, right, down),
        (Cursor::ResizeVertical, across, bottom),
        (Cursor::ResizeHorizontal, left, down),
    ];
    let count = if sides { 8 } else { 4 };
    all.into_iter().take(count).map(|(cursor, x, y)| Grip {
        cursor,
        at: Point::new(x, y),
    })
}

impl Annotator {
    fn grip_at(&self, at: Point) -> Option<Grip> {
        let reach = GRIP_REACH * self.scale;
        let away = |grip: &Grip| distance(grip.at, at);
        // On a narrow picture they are close together.
        grips(self.frame(), self.free)
            .filter(|grip| self.resizing && away(grip) <= reach)
            .min_by(|a, b| away(a).total_cmp(&away(b)))
    }

    pub fn holds_grip(&self, at: Point) -> bool {
        self.grip_at(at).is_some()
    }

    pub fn pulled_to(&self) -> Option<Point> {
        self.pulled.as_ref().map(|pulled| pulled.at)
    }

    /// `None`: the event is not of a grip.
    pub(super) fn pull_grip<C>(&mut self, event: &Event) -> Option<Vec<Effect<C>>> {
        match *event {
            Event::PointerDown {
                at,
                button: Button::Primary,
                ..
            } => {
                let grip = self.grip_at(at)?.at;
                // A size not yet committed goes on from where it is.
                let effects = if self.sized.is_some() {
                    self.redraw()
                } else {
                    self.settle()
                };
                self.selection.clear();
                let frame = self.frame();
                let middle = Point::new(frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
                self.pulled = Some(Pulled {
                    at,
                    middle,
                    reach: Point::new(grip.x - middle.x, grip.y - middle.y),
                    slip: Point::new(at.x - grip.x, at.y - grip.y),
                    from: self.output_size(),
                });
                Some(effects)
            }
            Event::PointerMove { at, modifiers } => {
                let Some(pulled) = &mut self.pulled else {
                    let cursor = self.grip_at(at)?.cursor;
                    if self.cursor == Some(cursor) {
                        return Some(Vec::new());
                    }
                    self.cursor = Some(cursor);
                    return Some(vec![Effect::Cursor(cursor)]);
                };
                pulled.at = at;
                self.pull(modifiers)
            }
            Event::PointerUp {
                button: Button::Primary,
                ..
            } => {
                self.pulled.take()?;
                Some(self.redraw())
            }
            Event::Modifiers(modifiers) => self.pull(modifiers),
            _ => None,
        }
    }

    fn pull<C>(&mut self, modifiers: Modifiers) -> Option<Vec<Effect<C>>> {
        let pulled = self.pulled.as_ref()?;
        let part = |at: f64, slip: f64, middle: f64, reach: f64| {
            (reach != 0.0).then(|| ((at - slip - middle) / reach).max(0.0))
        };
        let Pulled {
            at,
            middle,
            reach,
            slip,
            from,
        } = pulled;
        let across = part(at.x, slip.x, middle.x, reach.x);
        let down = part(at.y, slip.y, middle.y, reach.y);
        let (width, height) = (f64::from(from.width), f64::from(from.height));
        let full = self.full_size();
        let both = across.unwrap_or(0.0).max(down.unwrap_or(0.0));
        let wanted = if self.free != modifiers.shift {
            match (across, down) {
                (Some(part), None) => Wanted::Side {
                    wide: true,
                    length: width * part,
                    beside: from.height,
                },
                (None, Some(part)) => Wanted::Side {
                    wide: false,
                    length: height * part,
                    beside: from.width,
                },
                _ => Wanted::Sides(width * across.unwrap_or(1.0), height * down.unwrap_or(1.0)),
            }
        } else if Stretch::between(full, *from).is_none() {
            Wanted::Scale(both * width / f64::from(full.width))
        } else {
            Wanted::Sides(width * both, height * both)
        };
        let before = self.redraw();
        self.show_size(wanted);
        Some(before)
    }
}
