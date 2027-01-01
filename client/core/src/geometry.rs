//! Physical pixels, origin top left, y down.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn from_corners(a: Point, b: Point) -> Self {
        Self::new(
            a.x.min(b.x),
            a.y.min(b.y),
            (a.x - b.x).abs(),
            (a.y - b.y).abs(),
        )
    }

    pub fn center(self) -> Point {
        Point::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn right(self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    pub fn contains(self, point: Point) -> bool {
        point.x >= self.x && point.x < self.right() && point.y >= self.y && point.y < self.bottom()
    }

    /// Negative `by` grows the rectangle.
    pub fn inset(self, by: f64) -> Self {
        Self::new(
            self.x + by,
            self.y + by,
            self.width - 2.0 * by,
            self.height - 2.0 * by,
        )
    }

    /// Above, below, left and right of `hole`, which lies inside.
    pub fn around(self, hole: Self) -> [Self; 4] {
        let (width, height) = (hole.x - self.x, hole.height);
        [
            Self::new(self.x, self.y, self.width, hole.y - self.y),
            Self::new(
                self.x,
                hole.bottom(),
                self.width,
                self.bottom() - hole.bottom(),
            ),
            Self::new(self.x, hole.y, width, height),
            Self::new(hole.right(), hole.y, self.right() - hole.right(), height),
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelSize {
    pub width: u32,
    pub height: u32,
}

/// Whole pixels: areas that select pixels (capture, crop, redaction).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    /// Every pixel `rect` touches, even partly.
    pub fn covering(rect: Rect) -> Self {
        let (x, y) = (rect.x.floor(), rect.y.floor());
        Self {
            x: x as i32,
            y: y as i32,
            width: (rect.right().ceil() - x) as u32,
            height: (rect.bottom().ceil() - y) as u32,
        }
    }

    /// It and what completes it to whole cells of `side`.
    pub fn by(self, side: u32) -> Self {
        let side = side.max(1);
        let axis = |start: i32, length: u32| {
            let first = start.div_euclid(side as i32) * side as i32;
            (
                first,
                (length + (start - first) as u32).next_multiple_of(side),
            )
        };
        let ((x, width), (y, height)) = (axis(self.x, self.width), axis(self.y, self.height));
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// The part inside an image of `size`; empty when there is none.
    pub fn within(self, size: PixelSize) -> Self {
        let clamp = |start: i32, length: u32, limit: u32| {
            let end = (i64::from(start) + i64::from(length)).clamp(0, limit.into());
            let start = i64::from(start).clamp(0, end);
            (start as i32, (end - start) as u32)
        };
        let (x, width) = clamp(self.x, self.width, size.width);
        let (y, height) = clamp(self.y, self.height, size.height);
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn size(self) -> PixelSize {
        PixelSize {
            width: self.width,
            height: self.height,
        }
    }
}

impl From<PixelRect> for Rect {
    fn from(r: PixelRect) -> Self {
        Rect::new(r.x.into(), r.y.into(), r.width.into(), r.height.into())
    }
}

impl From<PixelSize> for Rect {
    fn from(s: PixelSize) -> Self {
        Rect::new(0.0, 0.0, s.width.into(), s.height.into())
    }
}

/// Scale, then translate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub scale_x: f64,
    pub scale_y: f64,
    pub dx: f64,
    pub dy: f64,
}

impl Transform {
    /// Maps `from` (not empty) onto `to`; swap the arguments for the inverse.
    pub fn map(from: Rect, to: Rect) -> Self {
        let scale_x = to.width / from.width;
        let scale_y = to.height / from.height;
        Self {
            scale_x,
            scale_y,
            dx: to.x - from.x * scale_x,
            dy: to.y - from.y * scale_y,
        }
    }

    pub fn apply(self, point: Point) -> Point {
        Point::new(
            point.x * self.scale_x + self.dx,
            point.y * self.scale_y + self.dy,
        )
    }

    pub fn apply_rect(self, rect: Rect) -> Rect {
        Rect::from_corners(
            self.apply(Point::new(rect.x, rect.y)),
            self.apply(Point::new(rect.right(), rect.bottom())),
        )
    }
}
