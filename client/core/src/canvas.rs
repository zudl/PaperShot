use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::geometry::{PixelSize, Point, Rect, Size, Transform};

#[cfg(test)]
pub mod recording;

/// sRGB, straight alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const WHITE: Self = Self::rgb(255, 255, 255);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    pub fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

/// sRGB BGRA8, premultiplied, rows without padding. Cloning shares the pixels, and they never
/// change. A cache keyed by the address of `pixels` must hold a clone: a freed address is reused.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub size: PixelSize,
    pub pixels: Arc<Vec<u8>>,
}

impl Image {
    pub fn new(size: PixelSize, pixels: Vec<u8>) -> Self {
        assert_eq!(
            pixels.len(),
            size.width as usize * size.height as usize * 4,
            "pixel buffer does not match {size:?}"
        );
        Self {
            size,
            pixels: Arc::new(pixels),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    Move(Point),
    Line(Point),
    Cubic(Point, Point, Point),
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path(pub Vec<Segment>);

impl Path {
    /// A single point becomes a zero-length line: a dot under round caps.
    pub fn polyline(points: &[Point]) -> Self {
        let Some(first) = points.first() else {
            return Self::default();
        };
        let rest = if points.len() == 1 {
            points
        } else {
            &points[1..]
        };
        let mut path = vec![Segment::Move(*first)];
        path.extend(rest.iter().copied().map(Segment::Line));
        Self(path)
    }

    pub fn polygon(points: &[Point]) -> Self {
        let mut path = Self::polyline(points);
        path.0.push(Segment::Close);
        path
    }

    pub fn rect(rect: Rect) -> Self {
        Self::polygon(&[
            Point::new(rect.x, rect.y),
            Point::new(rect.right(), rect.y),
            Point::new(rect.right(), rect.bottom()),
            Point::new(rect.x, rect.bottom()),
        ])
    }

    pub fn ellipse(rect: Rect) -> Self {
        Self::rounded(rect, rect.width / 2.0, rect.height / 2.0)
    }

    pub fn rounded_rect(rect: Rect, radius: f64) -> Self {
        let radius = radius.min(rect.width / 2.0).min(rect.height / 2.0);
        Self::rounded(rect, radius, radius)
    }

    fn rounded(rect: Rect, rx: f64, ry: f64) -> Self {
        // Distance from a corner to the control points of a cubic quarter circle, in radii.
        const K: f64 = 1.0 - 0.552_284_749_830_793_6;
        let (l, t, r, b) = (rect.x, rect.y, rect.right(), rect.bottom());
        let p = Point::new;
        Self(vec![
            Segment::Move(p(l + rx, t)),
            Segment::Line(p(r - rx, t)),
            Segment::Cubic(p(r - rx * K, t), p(r, t + ry * K), p(r, t + ry)),
            Segment::Line(p(r, b - ry)),
            Segment::Cubic(p(r, b - ry * K), p(r - rx * K, b), p(r - rx, b)),
            Segment::Line(p(l + rx, b)),
            Segment::Cubic(p(l + rx * K, b), p(l, b - ry * K), p(l, b - ry)),
            Segment::Line(p(l, t + ry)),
            Segment::Cubic(p(l, t + ry * K), p(l + rx * K, t), p(l + rx, t)),
            Segment::Close,
        ])
    }
}

/// Caps and joins are always round.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub width: f64,
    /// Lengths of a dash and of the gap after it, without the caps.
    pub dash: Option<[f64; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub size: f64,
    pub bold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    /// Visible outside the glyphs.
    pub width: f64,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    Smooth,
    Nearest,
}

pub trait TextMeasure {
    /// Advance width and line height of one line. The height depends only on the font, so an empty
    /// line has it too.
    fn measure(&self, text: &str, font: Font) -> Size;

    /// What of the box is painted.
    fn ink(&self, text: &str, font: Font) -> Rect;
}

/// Overlapping parts of one path cancel out (even-odd), in fills and in clips.
pub trait Canvas: TextMeasure {
    fn fill(&mut self, path: &Path, color: Color);
    fn stroke(&mut self, path: &Path, stroke: Stroke, color: Color);
    /// Stretches the whole image over `to`; clip to show a part.
    fn image(&mut self, image: &Image, to: Rect, sampling: Sampling);
    /// One line; `at` is the top left of the box `measure` returns.
    fn text(&mut self, text: &str, font: Font, at: Point, color: Color, outline: Option<Outline>);
    fn clip(&mut self, path: &Path);
    /// Applies to later calls, before the transforms already set.
    fn transform(&mut self, transform: Transform);
    /// Later calls go down from `at` instead of to the right, and to the left instead of down.
    fn turn(&mut self, at: Point);
    /// Saves clip and transform.
    fn save(&mut self);
    fn restore(&mut self);
    /// Until `end_group`, calls paint one picture, which then fades as a whole: what overlaps in it
    /// gets no darker. Nothing outside `area` is painted. Balanced with `save` and `restore`.
    fn begin_group(&mut self, area: Rect, opacity: f64);
    fn end_group(&mut self);
}
