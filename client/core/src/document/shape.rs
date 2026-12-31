use super::{Annotation, Shape, Style, label_box, pointer_start, step_disc};
use crate::canvas::{Path, Segment, TextMeasure};
use crate::geometry::{PixelRect, PixelSize, Point, Rect, Transform};

/// Of a picture whose output has other proportions. Marks follow it with their points only: text,
/// numbers and lines are as large as the lesser scale makes them, so no mark outgrows its place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stretch {
    /// Of an axis to the lesser one; one of them is 1.
    x: f64,
    y: f64,
}

impl Stretch {
    pub const NONE: Self = Self { x: 1.0, y: 1.0 };

    pub fn between(from: PixelSize, to: PixelSize) -> Self {
        let [from_x, from_y, to_x, to_y] =
            [from.width, from.height, to.width, to.height].map(f64::from);
        // Whole pixels: half of one is lost on each side.
        if (to_x * from_y - to_y * from_x).abs() <= (from_x + from_y) / 2.0 {
            return Self::NONE;
        }
        let (x, y) = (to_x / from_x, to_y / from_y);
        let least = x.min(y);
        Self {
            x: x / least,
            y: y / least,
        }
    }

    pub fn is_none(self) -> bool {
        self == Self::NONE
    }

    pub fn apply(self, at: Point) -> Point {
        Point::new(at.x * self.x, at.y * self.y)
    }

    pub fn undo(self, at: Point) -> Point {
        Point::new(at.x / self.x, at.y / self.y)
    }

    pub fn apply_to(self, area: Rect) -> Rect {
        let corner = self.apply(Point::new(area.x, area.y));
        Rect::from_corners(corner, self.apply(Point::new(area.right(), area.bottom())))
    }

    pub fn undo_to(self, area: Rect) -> Rect {
        if self.is_none() {
            return area;
        }
        let corner = self.undo(Point::new(area.x, area.y));
        Rect::from_corners(corner, self.undo(Point::new(area.right(), area.bottom())))
    }

    pub(super) fn path(self, points: &[Point]) -> Path {
        let mut path = Path::polyline(points);
        for segment in &mut path.0 {
            if let Segment::Move(at) | Segment::Line(at) = segment {
                *at = self.apply(*at);
            }
        }
        path
    }

    /// Width to height of what looks square.
    pub fn square(self) -> f64 {
        self.y / self.x
    }

    pub(super) fn undoing(self) -> Transform {
        Transform {
            scale_x: 1.0 / self.x,
            scale_y: 1.0 / self.y,
            dx: 0.0,
            dy: 0.0,
        }
    }
}

impl Annotation {
    /// Everything it paints, except the shade of a spotlight; of a step with any number.
    pub fn bounds(&self, stretch: Stretch, text: &dyn TextMeasure) -> Rect {
        self.painted(888, stretch, text)
    }

    pub fn painted(&self, step: usize, stretch: Stretch, text: &dyn TextMeasure) -> Rect {
        match self.shape {
            Shape::Redact { area, .. } => area.into(),
            _ => stretch.undo_to(self.extent(step, stretch, text)),
        }
    }

    /// Before `Stretch::undoing`.
    pub(super) fn extent(&self, step: usize, stretch: Stretch, text: &dyn TextMeasure) -> Rect {
        let Self { shape, style, .. } = self;
        let half = style.width / 2.0;
        let place = |at: &Point| stretch.apply(*at);
        match shape {
            Shape::Arrow { from, to } => {
                extent(Arrow::new(place(from), place(to), style).outline())
            }
            Shape::Line { from, to } => Rect::from_corners(place(from), place(to)).inset(-half),
            Shape::Rectangle { rect, .. } | Shape::Ellipse { rect, .. } => {
                stretch.apply_to(*rect).inset(-half)
            }
            Shape::Spotlight { rect } => stretch.apply_to(*rect),
            Shape::Redact { area, .. } => stretch.apply_to((*area).into()),
            Shape::Pen { points } | Shape::Highlighter { points } => {
                extent(points.iter().map(place)).inset(-half)
            }
            Shape::Label {
                at,
                text: content,
                pointer,
            } => {
                let area = label_box(text, place(at), content, style);
                let outlined = area.inset(-style.outline());
                pointer.map_or(outlined, |tip| {
                    let tip = place(&tip);
                    let arrow = Arrow::new(pointer_start(area, tip), tip, style);
                    union(outlined, extent(arrow.outline()))
                })
            }
            Shape::Step { center } => step_disc(text, place(center), &step.to_string(), style).0,
        }
    }

    /// `slop`: how far from the painted shape still counts.
    pub fn hit(&self, at: Point, slop: f64, stretch: Stretch, text: &dyn TextMeasure) -> bool {
        let Self { shape, style, .. } = self;
        let place = |at: &Point| stretch.apply(*at);
        let at = place(&at);
        let reach = style.width / 2.0 + slop;
        let arrow = |from: Point, to: Point| {
            let mut outline = Arrow::new(from, to, style).outline().to_vec();
            outline.push(outline[0]);
            inside(&outline, at) || near(outline, at, slop)
        };
        match shape {
            Shape::Arrow { from, to } => arrow(place(from), place(to)),
            Shape::Line { from, to } => near([place(from), place(to)], at, reach),
            Shape::Rectangle { rect, filled } => {
                let rect = stretch.apply_to(*rect);
                if *filled {
                    rect.inset(-slop).contains(at)
                } else {
                    near_border(rect, at, reach)
                }
            }
            Shape::Spotlight { rect } => near_border(stretch.apply_to(*rect), at, slop),
            Shape::Ellipse { rect, filled } => {
                let rect = stretch.apply_to(*rect);
                let (rx, ry) = ((rect.width / 2.0).max(0.5), (rect.height / 2.0).max(0.5));
                let (dx, dy) = (at.x - rect.x - rx, at.y - rect.y - ry);
                let level = (dx / rx).powi(2) + (dy / ry).powi(2) - 1.0;
                // First-order distance to the curve.
                let distance = level.abs() / (2.0 * (dx / (rx * rx)).hypot(dy / (ry * ry)));
                (*filled && level < 0.0) || distance <= reach
            }
            Shape::Pen { points } | Shape::Highlighter { points } => {
                near(points.iter().map(place), at, reach)
            }
            Shape::Label {
                at: corner,
                text: content,
                pointer,
            } => {
                let area = label_box(text, place(corner), content, style);
                let tip = pointer.as_ref().map(place);
                area.inset(-slop).contains(at)
                    || tip.is_some_and(|tip| arrow(pointer_start(area, tip), tip))
            }
            Shape::Step { center } => {
                // Wider than the disc, which is small to press.
                let radius = style.font().size * 0.9;
                distance(place(center), at) <= radius + slop
                    || self.extent(888, stretch, text).contains(at)
            }
            Shape::Redact { area, .. } => {
                let area = stretch.apply_to((*area).into());
                area.inset(-slop).contains(at)
            }
        }
    }
}

impl Shape {
    /// The box that resizing stretches; `None` for shapes without one.
    pub fn frame(&self) -> Option<Rect> {
        match self {
            Self::Rectangle { rect, .. }
            | Self::Spotlight { rect }
            | Self::Ellipse { rect, .. } => Some(*rect),
            Self::Redact { area, .. } => Some((*area).into()),
            Self::Pen { points } | Self::Highlighter { points } => {
                Some(extent(points.iter().copied()))
            }
            _ => None,
        }
    }

    pub fn set_frame(&mut self, mut to: Rect) {
        // An invisible shape could not be grabbed again.
        to.width = to.width.max(1.0);
        to.height = to.height.max(1.0);
        match self {
            Self::Rectangle { rect, .. }
            | Self::Spotlight { rect }
            | Self::Ellipse { rect, .. } => {
                *rect = to;
            }
            Self::Redact { area, .. } => *area = PixelRect::covering(to),
            Self::Pen { points } | Self::Highlighter { points } => {
                let mut from = extent(points.iter().copied());
                // A straight stroke has no thickness to stretch.
                if from.width == 0.0 {
                    from.width = to.width;
                }
                if from.height == 0.0 {
                    from.height = to.height;
                }
                let map = Transform::map(from, to);
                points
                    .iter_mut()
                    .for_each(|point| *point = map.apply(*point));
            }
            _ => {}
        }
    }

    pub fn translate(&mut self, dx: f64, dy: f64) {
        let shift = |point: &mut Point| {
            point.x += dx;
            point.y += dy;
        };
        match self {
            Self::Arrow { from, to } | Self::Line { from, to } => {
                shift(from);
                shift(to);
            }
            Self::Rectangle { rect, .. }
            | Self::Spotlight { rect }
            | Self::Ellipse { rect, .. } => {
                rect.x += dx;
                rect.y += dy;
            }
            Self::Pen { points } | Self::Highlighter { points } => {
                points.iter_mut().for_each(shift)
            }
            Self::Label { at, pointer, .. } => {
                shift(at);
                pointer.iter_mut().for_each(shift);
            }
            Self::Step { center } => shift(center),
            Self::Redact { area, .. } => {
                area.x += dx.round() as i32;
                area.y += dy.round() as i32;
            }
        }
    }
}

pub fn distance(a: Point, b: Point) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

pub fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    let (right, bottom) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
    Rect::new(x, y, right - x, bottom - y)
}

fn extent(points: impl IntoIterator<Item = Point>) -> Rect {
    let mut points = points.into_iter().map(|p| Rect::new(p.x, p.y, 0.0, 0.0));
    let first = points.next().unwrap_or_default();
    points.fold(first, union)
}

/// Widens from the tail to a head with a notched back. Sizes across are parts of `head`.
pub(super) struct Arrow {
    from: Point,
    along: Point,
    length: f64,
    head: f64,
}

impl Arrow {
    const TAIL: f64 = 0.107;
    const NECK: f64 = 0.33;
    const HALF_HEAD: f64 = 0.5;
    const NOTCH: f64 = 0.045;
    const RADIUS: f64 = 0.053;

    pub(super) fn new(from: Point, to: Point, style: &Style) -> Self {
        let length = distance(from, to);
        let divisor = if length == 0.0 { 1.0 } else { length };
        let head = (1.25 * (length * style.width).sqrt())
            .min(14.0 * style.width)
            .min(0.4 * length);
        Self {
            from,
            along: Point::new((to.x - from.x) / divisor, (to.y - from.y) / divisor),
            length,
            head,
        }
    }

    fn at(&self, along: f64, aside: f64) -> Point {
        let Point { x, y } = self.along;
        Point::new(
            self.from.x + x * along - y * aside,
            self.from.y + y * along + x * aside,
        )
    }

    fn joint(&self) -> [f64; 2] {
        let back = self.length - self.head;
        [back, back + self.head * Self::NOTCH]
    }

    /// Sharp corners, in order; the painted shape is inside them.
    fn outline(&self) -> [Point; 7] {
        self.solid(0.0, Self::TAIL).map(|(corner, _)| corner)
    }

    /// Corners and their radii of the arrow without what is before `start`, where it is `width`
    /// wide.
    fn solid(&self, start: f64, width: f64) -> [(Point, f64); 7] {
        let [back, neck] = self.joint();
        let radius = self.head * Self::RADIUS;
        // The rounded tip ends where the arrow points.
        let sharp = radius * (Self::HALF_HEAD.hypot(1.0) / Self::HALF_HEAD - 1.0);
        let corner = |along, aside: f64, radius| (self.at(along, aside * self.head), radius);
        let end = width * self.head / 2.0;
        [
            corner(start, width / 2.0, end),
            corner(neck, Self::NECK / 2.0, 0.0),
            corner(back, Self::HALF_HEAD, radius),
            (self.at(self.length + sharp, 0.0), radius),
            corner(back, -Self::HALF_HEAD, radius),
            corner(neck, -Self::NECK / 2.0, 0.0),
            corner(start, -width / 2.0, end),
        ]
    }

    pub(super) fn path(&self, dashed: bool) -> Path {
        if !dashed {
            return rounded(&self.solid(0.0, Self::TAIL));
        }
        const DASH: f64 = 1.5;
        const GAP: f64 = 1.0;
        let [_, neck] = self.joint();
        let growth = Self::NECK / Self::TAIL;
        // Dashes and gaps are as long as the body is wide there: equal steps of its logarithm.
        let slope = (Self::NECK - Self::TAIL) * self.head / neck;
        let gaps = ((growth.ln() / slope - DASH) / (DASH + GAP)).round();
        let place = |step: f64| {
            let grown = growth.powf(step / (gaps * (DASH + GAP) + DASH));
            (neck * (grown - 1.0) / (growth - 1.0), Self::TAIL * grown)
        };
        let mut path = Path::default();
        for dash in 0..gaps as usize {
            let start = dash as f64 * (DASH + GAP);
            let [(a, thin), (b, thick)] = [place(start), place(start + DASH)];
            let [thin, thick] = [thin, thick].map(|width| width * self.head / 2.0);
            path.0.extend(
                rounded(&[
                    (self.at(a, thin), thin),
                    (self.at(b, thick), thick),
                    (self.at(b, -thick), thick),
                    (self.at(a, -thin), thin),
                ])
                .0,
            );
        }
        let (start, width) = place(gaps * (DASH + GAP));
        path.0.extend(rounded(&self.solid(start, width)).0);
        path
    }
}

fn rounded(corners: &[(Point, f64)]) -> Path {
    let count = corners.len();
    let mut path = Vec::new();
    for (index, &(corner, radius)) in corners.iter().enumerate() {
        let towards = |other: usize| {
            let (other, _) = corners[other % count];
            let length = distance(corner, other);
            Point::new((other.x - corner.x) / length, (other.y - corner.y) / length)
        };
        let (a, b) = (towards(index + count - 1), towards(index + 1));
        let on = |side: Point, by: f64| Point::new(corner.x + side.x * by, corner.y + side.y * by);
        let angle = (a.x * b.x + a.y * b.y).clamp(-1.0, 1.0).acos();
        let cut = radius / (angle / 2.0).tan();
        let start = on(a, cut);
        path.push(if index == 0 {
            Segment::Move(start)
        } else {
            Segment::Line(start)
        });
        if radius > 0.0 {
            // The cubic closest to the arc.
            let pull = cut - radius * 4.0 / 3.0 * ((std::f64::consts::PI - angle) / 4.0).tan();
            path.push(Segment::Cubic(on(a, pull), on(b, pull), on(b, cut)));
        }
    }
    path.push(Segment::Close);
    Path(path)
}

fn inside(outline: &[Point], at: Point) -> bool {
    let crossed = outline.windows(2).filter(|ends| {
        let (a, b) = (ends[0], ends[1]);
        (a.y > at.y) != (b.y > at.y) && at.x < a.x + (at.y - a.y) / (b.y - a.y) * (b.x - a.x)
    });
    crossed.count() % 2 == 1
}

fn near(points: impl IntoIterator<Item = Point>, at: Point, reach: f64) -> bool {
    let mut points = points.into_iter();
    let Some(mut a) = points.next() else {
        return false;
    };
    distance(a, at) <= reach
        || points.any(|b| {
            let a = std::mem::replace(&mut a, b);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let length = dx * dx + dy * dy;
            let along = if length == 0.0 {
                0.0
            } else {
                (((at.x - a.x) * dx + (at.y - a.y) * dy) / length).clamp(0.0, 1.0)
            };
            distance(Point::new(a.x + along * dx, a.y + along * dy), at) <= reach
        })
}

fn near_border(rect: Rect, at: Point, reach: f64) -> bool {
    let inner = rect.inset(reach);
    rect.inset(-reach).contains(at)
        && !(inner.width > 0.0 && inner.height > 0.0 && inner.contains(at))
}
