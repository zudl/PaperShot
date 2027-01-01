mod shape;

use shape::Arrow;
pub use shape::{Stretch, distance, union};

use std::cell::OnceCell;
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::canvas::{Canvas, Color, Font, Image, Outline, Path, Sampling, Stroke, TextMeasure};
use crate::geometry::{PixelRect, PixelSize, Point, Rect, Transform};

pub const PALETTE: [Color; 7] = [
    Color::rgb(0xE5, 0x04, 0x04),
    Color::rgb(0xFF, 0x95, 0x00),
    Color::rgb(0xFF, 0xD6, 0x0A),
    Color::rgb(0x2D, 0xB8, 0x4D),
    Color::rgb(0x0A, 0x84, 0xFF),
    Color::BLACK,
    Color::WHITE,
];

pub const MAX_OUTPUT: u32 = 16384;

/// Pixels of an enlarged output, unless the picture has more, and of a canvas grown by marks,
/// unless twice the picture is more.
const MAX_PIXELS: u64 = 60_000_000;

const SPOTLIGHT_SHADE: Color = Color::BLACK.with_alpha(140);
const HIGHLIGHTER_ALPHA: u8 = 100;
/// Side of a cell of a cover; cells stretch to fill the area with whole ones.
const COVER_CELL: u32 = 12;

/// Edits of one capture, in its pixels.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Document {
    /// Bottom to top.
    pub annotations: Vec<Annotation>,
    pub crop: Option<PixelRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canvas: Option<PixelRect>,
    pub output_size: Option<PixelSize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub shape: Shape,
    pub style: Style,
    /// The user cropped a part of it away: that stays unseen on a larger canvas too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Style {
    pub color: Color,
    /// Labels and steps scale with it too.
    pub width: f64,
    pub dashed: bool,
    /// Percent. Nothing for spotlights and redactions, which always cover in full.
    #[serde(default = "opaque", skip_serializing_if = "is_opaque")]
    pub opacity: u8,
}

pub(crate) const OPAQUE: u8 = 100;

fn opaque() -> u8 {
    OPAQUE
}

pub(crate) fn is_opaque(opacity: &u8) -> bool {
    *opacity >= OPAQUE
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Shape {
    Arrow {
        from: Point,
        to: Point,
    },
    Line {
        from: Point,
        to: Point,
    },
    Rectangle {
        rect: Rect,
        filled: bool,
    },
    /// Darkens everything outside all spotlights, under the other annotations.
    Spotlight {
        rect: Rect,
    },
    Ellipse {
        rect: Rect,
        filled: bool,
    },
    Pen {
        points: Vec<Point>,
    },
    Highlighter {
        points: Vec<Point>,
    },
    Label {
        /// Top left of the text.
        at: Point,
        text: String,
        pointer: Option<Point>,
    },
    /// Numbered by its place among the steps.
    Step {
        center: Point,
    },
    Redact {
        area: PixelRect,
        look: RedactLook,
    },
}

/// None of them shows anything of what it covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RedactLook {
    #[default]
    Blur,
    Mosaic,
    Solid,
}

pub struct Source {
    original: Image,
    redactions: Vec<(PixelRect, RedactLook)>,
    visible: PixelRect,
    covers: Vec<Cover>,
    /// This part of the capture as it may be seen: the only pixels that are painted.
    clean: Option<(PixelRect, Image)>,
    opaque: OnceCell<bool>,
}

struct Cover {
    /// Inside the capture, not empty.
    area: PixelRect,
    /// Stretched over the area.
    cells: Image,
    sampling: Sampling,
}

impl Source {
    pub fn new(original: Image) -> Self {
        Self {
            original,
            redactions: Vec::new(),
            visible: PixelRect::default(),
            covers: Vec::new(),
            clean: None,
            opaque: OnceCell::new(),
        }
    }

    pub fn size(&self) -> PixelSize {
        self.original.size
    }

    /// Whether what a larger canvas adds is white; else it is transparent, as parts of the capture.
    fn is_opaque(&self) -> bool {
        *self.opaque.get_or_init(|| {
            let pixels = self.original.pixels.as_chunks::<4>().0;
            pixels.iter().all(|pixel| pixel[3] == 255)
        })
    }

    /// `visible` with the redacted pixels replaced. A cover painted over the original would let it
    /// show through at scaled or antialiased edges.
    fn clean(&mut self, visible: PixelRect) -> Image {
        if let Some((part, clean)) = &self.clean
            && *part == visible
        {
            return clean.clone();
        }
        // First: two of them may not fit in memory.
        self.clean = None;
        let clean = self.redacted(visible);
        self.clean = Some((visible, clean.clone()));
        clean
    }

    fn redacted(&self, visible: PixelRect) -> Image {
        let part = cut(&self.original, visible);
        if self.covers.is_empty() {
            return part;
        }
        let mut pixels = Arc::unwrap_or_clone(part.pixels);
        for cover in &self.covers {
            let area = cover.area;
            let (left, top) = (area.x - visible.x, area.y - visible.y);
            let covered = PixelRect {
                x: left,
                y: top,
                ..area
            }
            .within(visible.size());
            let columns = cover.columns(covered.x - left, covered.width);
            for (y, row) in (covered.y - top..).zip(rows(visible.size(), covered)) {
                cover.fill(y as u32, &columns, pixels[row].as_chunks_mut::<4>().0);
            }
        }
        Image::new(visible.size(), pixels)
    }
}

/// Two cells and how far a pixel is from the first to the second.
type Between = (usize, usize, f32);

impl Cover {
    fn between(&self, at: u32, length: u32, count: u32) -> Between {
        let at = (f64::from(at) + 0.5) * f64::from(count) / f64::from(length);
        if self.sampling == Sampling::Nearest {
            return (at as usize, at as usize, 0.0);
        }
        // From the middle of a cell to the next one.
        let at = (at - 0.5).clamp(0.0, f64::from(count - 1));
        let next = (at as usize + 1).min(count as usize - 1);
        (at as usize, next, at.fract() as f32)
    }

    /// Positions count from the corner of the area.
    fn columns(&self, first: i32, count: u32) -> Vec<Between> {
        let columns = first as u32..first as u32 + count;
        let place = |x| self.between(x, self.area.width, self.cells.size.width);
        columns.map(place).collect()
    }

    fn fill(&self, y: u32, columns: &[Between], pixels: &mut [[u8; 4]]) {
        let (top, bottom, down) = self.between(y, self.area.height, self.cells.size.height);
        let cells = self.cells.pixels.as_chunks::<4>().0;
        let line = |row: usize| cells.chunks_exact(self.cells.size.width as usize).nth(row);
        let (Some(top), Some(bottom)) = (line(top), line(bottom)) else {
            return;
        };
        let mix = |a: f32, b: f32, part: f32| a + (b - a) * part;
        let line: Vec<[f32; 4]> = top
            .iter()
            .zip(bottom)
            .map(|(a, b)| [0, 1, 2, 3].map(|i| mix(a[i].into(), b[i].into(), down)))
            .collect();
        for (pixel, &(left, right, across)) in pixels.iter_mut().zip(columns) {
            let (a, b) = (line[left], line[right]);
            *pixel = [0, 1, 2, 3].map(|i| (mix(a[i], b[i], across) + 0.5) as u8);
        }
    }
}

/// Covers take their colours only from visible pixels at the edges of redacted areas, so nothing
/// under any of them, or cropped away, can be read back.
fn covers(image: &Image, redactions: &[(PixelRect, RedactLook)], visible: PixelRect) -> Vec<Cover> {
    const SOLID: [u8; 4] = [0x20, 0x20, 0x20, 0xFF];
    let redactions: Vec<(PixelRect, RedactLook)> = redactions
        .iter()
        .map(|(area, look)| (area.within(image.size), *look))
        .filter(|(area, _)| area.width > 0 && area.height > 0)
        .collect();
    let holds = |area: PixelRect, (x, y): (i32, i32)| {
        x >= area.x
            && y >= area.y
            && x < area.x + area.width as i32
            && y < area.y + area.height as i32
    };
    let edge = |area: PixelRect| {
        let (right, bottom) = (area.x + area.width as i32, area.y + area.height as i32);
        let rows = (area.x..right).flat_map(move |x| [(x, area.y - 1), (x, bottom)]);
        let columns = (area.y..bottom).flat_map(move |y| [(area.x - 1, y), (right, y)]);
        rows.chain(columns).filter(|&point| {
            holds(visible, point)
                && image.pixels
                    [(point.1 as usize * image.size.width as usize + point.0 as usize) * 4 + 3]
                    != 0
                && !redactions.iter().any(|&(area, _)| holds(area, point))
        })
    };
    let cover = |(area, look): (PixelRect, RedactLook)| {
        let mut samples = Vec::new();
        if look != RedactLook::Solid {
            samples.extend(edge(area));
            if samples.is_empty() {
                // Surrounded by other areas. If any clean pixel is left, one touches some area.
                samples.extend(redactions.iter().flat_map(|&(area, _)| edge(area)));
            }
        }
        let (size, pixels) = if samples.is_empty() {
            let size = PixelSize {
                width: 1,
                height: 1,
            };
            (size, SOLID.to_vec())
        } else if look == RedactLook::Mosaic {
            mosaic(image, area, &samples)
        } else {
            blur(image, area, &samples)
        };
        Cover {
            area,
            cells: Image::new(size, pixels),
            sampling: if look == RedactLook::Blur {
                Sampling::Smooth
            } else {
                Sampling::Nearest
            },
        }
    };
    redactions.iter().copied().map(cover).collect()
}

fn colour(image: &Image, (x, y): (i32, i32)) -> [u8; 3] {
    let at = (y as usize * image.size.width as usize + x as usize) * 4;
    [0, 1, 2].map(|channel| image.pixels[at + channel])
}

fn mosaic(image: &Image, area: PixelRect, samples: &[(i32, i32)]) -> (PixelSize, Vec<u8>) {
    let size = PixelSize {
        width: area.width.div_ceil(COVER_CELL),
        height: area.height.div_ceil(COVER_CELL),
    };
    let mut pixels = Vec::with_capacity(size.width as usize * size.height as usize * 4);
    for cell in 0..u64::from(size.width) * u64::from(size.height) {
        let noise = scramble(cell);
        let sample = samples[(((noise >> 32) * samples.len() as u64) >> 32) as usize];
        // On a plain background equal cells would look like nothing was hidden.
        let shade = 224 + (noise % 32) as u32;
        pixels
            .extend(colour(image, sample).map(|channel| (u32::from(channel) * shade / 255) as u8));
        pixels.push(255);
    }
    (size, pixels)
}

fn blur(image: &Image, area: PixelRect, samples: &[(i32, i32)]) -> (PixelSize, Vec<u8>) {
    // Few cells are enough for a smooth fill, and few samples keep dragging a large area fast.
    let size = PixelSize {
        width: area.width.div_ceil(COVER_CELL).min(16),
        height: area.height.div_ceil(COVER_CELL).min(16),
    };
    // Odd: samples of opposite sides alternate.
    let samples: Vec<(Point, [u8; 3])> = samples
        .iter()
        .step_by((samples.len() / 256) | 1)
        .map(|&at| (Point::new(at.0.into(), at.1.into()), colour(image, at)))
        .collect();
    let middle = |cell: u32, start: i32, length: u32, count: u32| {
        f64::from(start) + (f64::from(cell) + 0.5) * f64::from(length) / f64::from(count)
    };
    let mut pixels = Vec::with_capacity(size.width as usize * size.height as usize * 4);
    for row in 0..size.height {
        for column in 0..size.width {
            let x = middle(column, area.x, area.width, size.width);
            let y = middle(row, area.y, area.height, size.height);
            let mut total = 0.0;
            let mut mixed = [0.0; 3];
            for (at, colour) in &samples {
                let weight = 1.0 / ((at.x - x).powi(2) + (at.y - y).powi(2) + 1.0);
                total += weight;
                for (sum, channel) in mixed.iter_mut().zip(colour) {
                    *sum += weight * f64::from(*channel);
                }
            }
            pixels.extend(mixed.map(|sum| (sum / total).round() as u8));
            pixels.push(255);
        }
    }
    (size, pixels)
}

/// SplitMix64: the same pattern on every paint.
fn scramble(value: u64) -> u64 {
    let z = value.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn whole(size: PixelSize) -> PixelRect {
    PixelRect {
        x: 0,
        y: 0,
        width: size.width,
        height: size.height,
    }
}

pub fn cut(image: &Image, area: PixelRect) -> Image {
    if area.size() == image.size {
        return image.clone();
    }
    let mut pixels = Vec::with_capacity(area.width as usize * area.height as usize * 4);
    for row in rows(image.size, area) {
        pixels.extend_from_slice(&image.pixels[row]);
    }
    Image::new(area.size(), pixels)
}

/// Byte ranges of the rows of `area`, which lies inside an image of `size`.
fn rows(size: PixelSize, area: PixelRect) -> impl Iterator<Item = Range<usize>> {
    let (x, y) = (area.x as usize, area.y as usize);
    (y..y + area.height as usize).map(move |row| {
        let start = (row * size.width as usize + x) * 4;
        start..start + area.width as usize * 4
    })
}

pub struct Showing<'a> {
    /// In pixels of the capture.
    pub area: PixelRect,
    /// What is cropped away too.
    pub everything: bool,
    /// The text of this label is left to the native field.
    pub typing: Option<usize>,
    /// These are being changed: also seen outside `area`.
    pub changing: &'a [usize],
}

impl Document {
    pub(crate) fn rebase_capture(&mut self, from: PixelSize, to: PixelSize) {
        self.annotations
            .retain(|annotation| match annotation.shape {
                Shape::Redact { area, .. } => {
                    let visible = area.within(from);
                    visible.width > 0 && visible.height > 0
                }
                _ => true,
            });
        let map = Transform::map(from.into(), to.into());
        for Annotation { shape, style, .. } in &mut self.annotations {
            style.width *= map.scale_x.min(map.scale_y);
            match shape {
                Shape::Arrow { from, to } | Shape::Line { from, to } => {
                    *from = map.apply(*from);
                    *to = map.apply(*to);
                }
                Shape::Rectangle { rect: area, .. }
                | Shape::Ellipse { rect: area, .. }
                | Shape::Spotlight { rect: area } => *area = map.apply_rect(*area),
                Shape::Pen { points } | Shape::Highlighter { points } => {
                    for point in points {
                        *point = map.apply(*point);
                    }
                }
                Shape::Label { at, pointer, .. } => {
                    *at = map.apply(*at);
                    *pointer = pointer.map(|point| map.apply(point));
                }
                Shape::Step { center } => *center = map.apply(*center),
                Shape::Redact { area, .. } => {
                    // The resize filter can mix hidden pixels into neighbours used by covers.
                    *area = PixelRect::covering(map.apply_rect((*area).into()).inset(-1.0));
                }
            }
        }
    }

    pub fn output_size(&self, source: PixelSize) -> PixelSize {
        self.output_size.unwrap_or(self.canvas(source).size())
    }

    /// Pixels to a point in the output of a picture with `density`: a smaller one is as large in
    /// other applications as the picture, until there is one pixel to a point.
    pub fn density(&self, source: PixelSize, density: f64) -> f64 {
        let (output, full) = (self.output_size(source), self.canvas(source).size());
        let part = match whole_part(output, full) {
            Some(part) => 1.0 / f64::from(part),
            None => f64::from(output.width) / f64::from(full.width.max(1)),
        };
        (density * part).max(1.0).min(density)
    }

    /// Where the capture is seen.
    pub fn window(&self, source: PixelSize) -> PixelRect {
        self.crop.unwrap_or(whole(source))
    }

    /// In pixels of the capture.
    pub fn canvas(&self, source: PixelSize) -> PixelRect {
        self.canvas.unwrap_or(self.window(source))
    }

    /// Of the marks. Those of an output that keeps the proportions are not stretched.
    pub fn stretch(&self, source: PixelSize) -> Stretch {
        Stretch::between(self.canvas(source).size(), self.output_size(source))
    }

    /// Makes the canvas as large as the marks need, with `margin` around them. A mark that was
    /// there when the user cropped counts again once its shape changes after `before`.
    pub fn fit_canvas(
        &mut self,
        before: &Self,
        source: PixelSize,
        margin: f64,
        text: &dyn TextMeasure,
    ) {
        let window = self.window(source);
        let stretch = self.stretch(source);
        let base = Rect::from(window);
        let recropped = self.crop != before.crop;
        let mut area = base;
        let mut step = 0;
        for annotation in &mut self.annotations {
            step += usize::from(matches!(annotation.shape, Shape::Step { .. }));
            if matches!(
                annotation.shape,
                Shape::Redact { .. } | Shape::Spotlight { .. }
            ) {
                continue;
            }
            let painted = annotation.painted(step, stretch, text);
            // Half a stroke over the edge is of a frame drawn along it.
            let half = annotation.style.width / 2.0;
            let half = stretch.undo(Point::new(half, half));
            let leaves = |area: Rect| {
                painted.x + half.x < area.x
                    || painted.y + half.y < area.y
                    || painted.right() - half.x > area.right()
                    || painted.bottom() - half.y > area.bottom()
            };
            let old = before.annotations.iter();
            let old = old.clone().find(|old| old.shape == annotation.shape);
            // Without a canvas before, what left the picture was not to be seen: cropped away, or
            // outside the area that was annotated on the screen.
            annotation.cut = old.is_some_and(|old| match recropped {
                true => leaves(base) && (self.crop.is_some() || old.cut),
                false => old.cut || before.canvas.is_none() && leaves(base),
            });
            if annotation.cut || !leaves(base) {
                continue;
            }
            let (mut left, mut top) = (area.x, area.y);
            let (mut right, mut bottom) = (area.right(), area.bottom());
            if painted.x + half.x < base.x {
                left = left.min(painted.x - margin);
            }
            if painted.y + half.y < base.y {
                top = top.min(painted.y - margin);
            }
            if painted.right() - half.x > base.right() {
                right = right.max(painted.right() + margin);
            }
            if painted.bottom() - half.y > base.bottom() {
                bottom = bottom.max(painted.bottom() + margin);
            }
            area = Rect::from_corners(Point::new(left, top), Point::new(right, bottom));
        }
        let old = self.canvas(source).size();
        let canvas = limited(base, area);
        self.canvas = (canvas != window).then_some(canvas);
        self.output_size = self
            .output_size
            .map(|size| rescaled(size, old, canvas.size()));
    }

    pub fn painted(&self, index: usize, source: PixelSize, text: &dyn TextMeasure) -> Rect {
        let steps = self.annotations[..=index].iter();
        let steps = steps.filter(|a| matches!(a.shape, Shape::Step { .. }));
        self.annotations[index].painted(steps.count(), self.stretch(source), text)
    }

    /// The final picture: cropped, resized, at the origin.
    pub fn paint_output(&self, canvas: &mut dyn Canvas, source: &mut Source) {
        let output = Rect::from(self.output_size(source.size()));
        let area = self.canvas(source.size());
        if area.width == 0 || area.height == 0 {
            return;
        }
        canvas.save();
        canvas.clip(&Path::rect(output));
        canvas.transform(Transform::map(area.into(), output));
        self.update(source);
        let visible = source.visible;
        if visible != area && source.is_opaque() {
            canvas.fill(&Path::rect(area.into()), Color::WHITE);
        }
        if visible.width > 0 && visible.height > 0 {
            // Scaling mixes neighbouring pixels: those outside the crop must not be there.
            canvas.image(&source.clean(visible), visible.into(), Sampling::Smooth);
        }
        self.paint_annotations(canvas, source.size(), &Showing::output(area));
        canvas.restore();
    }

    /// The capture with annotations, in its own pixels; the output size is ignored.
    pub fn paint(
        &self,
        canvas: &mut dyn Canvas,
        source: &mut Source,
        sampling: Sampling,
        showing: &Showing,
    ) {
        let size = source.size();
        self.update(source);
        let area = showing.area;
        let window = if showing.everything {
            whole(size)
        } else {
            source.visible
        };
        canvas.save();
        canvas.clip(&Path::rect(area.into()));
        if window != area && source.is_opaque() {
            canvas.fill(&Path::rect(area.into()), Color::WHITE);
        }
        if window.width > 0 && window.height > 0 {
            canvas.image(&source.clean(window), window.into(), sampling);
        }
        canvas.restore();
        self.paint_annotations(canvas, size, showing);
    }

    fn update(&self, source: &mut Source) {
        let visible = self
            .crop
            .unwrap_or(whole(source.size()))
            .within(source.size());
        let redactions = self.annotations.iter().filter_map(|a| match a.shape {
            Shape::Redact { area, look } => Some((area, look)),
            _ => None,
        });
        if source.visible == visible && redactions.clone().eq(source.redactions.iter().copied()) {
            return;
        }
        source.redactions = redactions.collect();
        source.visible = visible;
        source.clean = None;
        source.covers = covers(&source.original, &source.redactions, visible);
    }

    fn paint_annotations(&self, canvas: &mut dyn Canvas, source: PixelSize, showing: &Showing) {
        self.paint_spotlights(canvas, showing.area.into());

        let stretch = self.stretch(source);
        let mut step = 0;
        for (index, annotation) in self.annotations.iter().enumerate() {
            let Annotation { shape, style, cut } = annotation;
            let place = |at: &Point| stretch.apply(*at);
            if matches!(shape, Shape::Spotlight { .. } | Shape::Redact { .. }) {
                continue;
            }
            step += usize::from(matches!(shape, Shape::Step { .. }));
            canvas.save();
            if *cut && !showing.everything {
                canvas.clip(&Path::rect(self.window(source).into()));
            } else if !showing.changing.contains(&index) {
                canvas.clip(&Path::rect(showing.area.into()));
            }
            if !stretch.is_none() {
                canvas.transform(stretch.undoing());
            }
            let fades = !is_opaque(&style.opacity);
            if fades {
                // Glyphs can stick out of the box of their text.
                let area = annotation
                    .extent(step, stretch, canvas)
                    .inset(-style.font().size);
                canvas.begin_group(area, f64::from(style.opacity) / f64::from(OPAQUE));
            }
            match shape {
                Shape::Arrow { from, to } => paint_arrow(canvas, place(from), place(to), style),
                Shape::Line { from, to } => {
                    let line = stretch.path(&[*from, *to]);
                    canvas.stroke(&line, style.stroke(), style.color);
                }
                Shape::Rectangle { rect, filled } => {
                    paint_closed(canvas, &Path::rect(stretch.apply_to(*rect)), *filled, style);
                }
                Shape::Ellipse { rect, filled } => {
                    paint_closed(
                        canvas,
                        &Path::ellipse(stretch.apply_to(*rect)),
                        *filled,
                        style,
                    );
                }
                Shape::Pen { points } => {
                    canvas.stroke(&stretch.path(points), style.solid_stroke(), style.color);
                }
                Shape::Highlighter { points } => canvas.stroke(
                    &stretch.path(points),
                    style.solid_stroke(),
                    style.color.with_alpha(HIGHLIGHTER_ALPHA),
                ),
                Shape::Label { at, text, pointer } => {
                    let at = place(at);
                    if let Some(tip) = pointer.as_ref().map(place) {
                        let from = pointer_start(label_box(canvas, at, text, style), tip);
                        paint_arrow(canvas, from, tip, style);
                    }
                    if showing.typing != Some(index) {
                        paint_label(canvas, at, text, style);
                    }
                }
                Shape::Step { center } => paint_step(canvas, place(center), step, style),
                Shape::Spotlight { .. } | Shape::Redact { .. } => {}
            }
            if fades {
                canvas.end_group();
            }
            canvas.restore();
        }
    }

    fn paint_spotlights(&self, canvas: &mut dyn Canvas, frame: Rect) {
        let mut spotlights = self
            .annotations
            .iter()
            .filter_map(|a| match a.shape {
                Shape::Spotlight { rect } => Some(rect),
                _ => None,
            })
            .peekable();
        if spotlights.peek().is_none() {
            return;
        }
        canvas.save();
        // One clip per hole: in a single even-odd path overlapping holes would fill again.
        for hole in spotlights {
            let mut outside = Path::rect(frame);
            outside.0.extend(Path::rect(hole).0);
            canvas.clip(&outside);
        }
        canvas.fill(&Path::rect(frame), SPOTLIGHT_SHADE);
        canvas.restore();
    }
}

impl Showing<'_> {
    fn output(area: PixelRect) -> Self {
        Self {
            area,
            everything: false,
            typing: None,
            changing: &[],
        }
    }
}

/// `area` around `base`, smaller where it would cost gigabytes: a mark is cut there.
fn limited(base: Rect, area: Rect) -> PixelRect {
    let (left, top) = (base.x - area.x, base.y - area.y);
    let (across, down) = (area.width - base.width, area.height - base.height);
    let most = (2.0 * base.width * base.height).max(MAX_PIXELS as f64);
    let grown = |part: f64| {
        PixelRect::covering(Rect::new(
            base.x - left * part,
            base.y - top * part,
            base.width + across * part,
            base.height + down * part,
        ))
    };
    let fits = |area: PixelRect| {
        f64::from(area.width) * f64::from(area.height) <= most
            && area.width.max(area.height) <= MAX_OUTPUT
    };
    if fits(grown(1.0)) {
        return grown(1.0);
    }
    let (mut part, mut step) = (0.0, 0.5);
    for _ in 0..24 {
        if fits(grown(part + step)) {
            part += step;
        }
        step /= 2.0;
    }
    grown(part)
}

/// The output of a new capture of `size`, with `scale` pixels to a point, at its size in points.
pub fn in_points(size: PixelSize, scale: f64) -> Option<PixelSize> {
    let part = scale as u32;
    (part > 1).then(|| PixelSize {
        width: (size.width / part).max(1),
        height: (size.height / part).max(1),
    })
}

/// How many pixels of `from` make one of `size`, up to the rounding; for a tiny one the fewest.
pub fn whole_part(size: PixelSize, from: PixelSize) -> Option<u32> {
    let near = |from: u32, size: u32, part: u32| {
        u64::from(from).abs_diff(u64::from(size) * u64::from(part)) < u64::from(part)
    };
    let mut parts = 1..=from.width / size.width.max(1) + 1;
    parts.find(|part| near(from.width, size.width, *part) && near(from.height, size.height, *part))
}

/// `size` of a picture of `from`, when it becomes one of `to`: the scale stays.
pub(crate) fn rescaled(size: PixelSize, from: PixelSize, to: PixelSize) -> PixelSize {
    if from == to {
        return size;
    }
    // Else the rounding of a small crop would grow with it.
    if let Some(part) = whole_part(size, from) {
        let of = |to: u32| f64::from((to / part).max(1));
        return allowed(of(to.width), of(to.height), to).0;
    }
    let of =
        |size: u32, to: u32, from: u32| f64::from(size) * f64::from(to) / f64::from(from.max(1));
    let width = of(size.width, to.width, from.width);
    let height = of(size.height, to.height, from.height);
    allowed(width, height, to).0
}

fn longest(full: PixelSize) -> u32 {
    MAX_OUTPUT.max(full.width).max(full.height)
}

fn most_pixels(full: PixelSize) -> u64 {
    MAX_PIXELS.max(u64::from(full.width) * u64::from(full.height))
}

/// The largest other side of an output with this one, of a picture of `full`.
pub(crate) fn longest_beside(side: u32, full: PixelSize) -> u32 {
    let most = most_pixels(full) / u64::from(side.max(1));
    most.clamp(1, longest(full).into()) as u32
}

/// An output of this size of a picture of `full`, and whether it had to be made smaller: it would
/// take gigabytes.
pub(crate) fn allowed(width: f64, height: f64, full: PixelSize) -> (PixelSize, bool) {
    let side = f64::from(longest(full));
    let most = most_pixels(full);
    let part = (side / width.max(height)).min((most as f64 / (width * height)).sqrt());
    let whole = |length: f64| ((length * part.min(1.0)).round() as u32).max(1);
    let mut size = PixelSize {
        width: whole(width),
        height: whole(height),
    };
    // Rounding can add a row.
    let mut limited = part < 1.0;
    while u64::from(size.width) * u64::from(size.height) > most {
        limited = true;
        let longer = if size.width > size.height {
            &mut size.width
        } else {
            &mut size.height
        };
        *longer -= 1;
    }
    (size, limited)
}

impl Style {
    pub fn font(&self) -> Font {
        Font {
            size: self.width * 6.0,
            bold: true,
        }
    }

    pub fn outline(&self) -> f64 {
        self.font().size / 12.0
    }

    fn stroke(&self) -> Stroke {
        Stroke {
            width: self.width,
            dash: self.dashed.then_some([self.width * 1.5, self.width * 2.5]),
        }
    }

    fn solid_stroke(&self) -> Stroke {
        Stroke {
            width: self.width,
            dash: None,
        }
    }
}

fn paint_closed(canvas: &mut dyn Canvas, path: &Path, filled: bool, style: &Style) {
    if filled {
        canvas.fill(path, style.color);
    } else {
        canvas.stroke(path, style.stroke(), style.color);
    }
}

fn paint_arrow(canvas: &mut dyn Canvas, from: Point, to: Point, style: &Style) {
    if from != to {
        let path = Arrow::new(from, to, style).path(style.dashed);
        canvas.fill(&path, style.color);
    }
}

pub fn label_box(measure: &dyn TextMeasure, at: Point, text: &str, style: &Style) -> Rect {
    let mut area = Rect::new(at.x, at.y, 0.0, 0.0);
    for line in text.split('\n') {
        let size = measure.measure(line, style.font());
        area.width = area.width.max(size.width);
        area.height += size.height;
    }
    area
}

/// Where the arrow of a label leaves its text: on the way from its middle to the tip.
pub fn pointer_start(text: Rect, tip: Point) -> Point {
    let middle = text.center();
    let (x, y) = (tip.x - middle.x, tip.y - middle.y);
    let part = |half: f64, way: f64| if way == 0.0 { 1.0 } else { half / way.abs() };
    let part = part(text.width / 2.0, x)
        .min(part(text.height / 2.0, y))
        .min(1.0);
    Point::new(middle.x + x * part, middle.y + y * part)
}

fn paint_label(canvas: &mut dyn Canvas, at: Point, text: &str, style: &Style) {
    let font = style.font();
    let outline = Outline {
        width: style.outline(),
        color: contrast(style.color),
    };
    let mut y = at.y;
    for line in text.split('\n') {
        canvas.text(line, font, Point::new(at.x, y), style.color, Some(outline));
        y += canvas.measure(line, font).height;
    }
}

fn paint_step(canvas: &mut dyn Canvas, center: Point, number: usize, style: &Style) {
    let number = number.to_string();
    let (disc, at) = step_disc(canvas, center, &number, style);
    let disc = Path::rounded_rect(disc, disc.height / 2.0);
    canvas.fill(&disc, style.color);
    canvas.text(&number, style.font(), at, contrast(style.color), None);
}

/// Close around the painted digits, and where their text begins. Longer numbers widen it with the
/// same margin at the sides.
fn step_disc(
    measure: &dyn TextMeasure,
    center: Point,
    number: &str,
    style: &Style,
) -> (Rect, Point) {
    let font = style.font();
    // Round digits reach a little over the others: all discs are of one size, and no digit dances.
    let digit = measure.ink("1", font);
    let painted = measure.ink(number, font);
    let height = digit.height * 1.45;
    let side = (height - measure.ink("0", font).width) / 2.0;
    let width = if number.len() == 1 {
        height
    } else {
        height.max(painted.width + 2.0 * side)
    };
    let disc = Rect::new(
        center.x - width / 2.0,
        center.y - height / 2.0,
        width,
        height,
    );
    let at = Point::new(
        center.x - painted.x - painted.width / 2.0,
        center.y - digit.y - digit.height / 2.0,
    );
    (disc, at)
}

pub fn contrast(color: Color) -> Color {
    let luma = 299 * u32::from(color.r) + 587 * u32::from(color.g) + 114 * u32::from(color.b);
    if luma > 150_000 {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

/// A document with undo. A gesture works on a clone and commits it once.
#[derive(Default)]
pub struct Edits {
    document: Document,
    undo: Vec<Document>,
    redo: Vec<Document>,
    /// The first undo step committed since `fit`.
    unfitted: Option<usize>,
    /// How many undo steps there are after the crop that gives its tool back when it is undone.
    crop: Option<usize>,
}

impl Edits {
    pub fn new(document: Document) -> Self {
        Self {
            document,
            ..Self::default()
        }
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    /// `false`: nothing changed, and there is no new undo step.
    pub fn commit(&mut self, document: Document) -> bool {
        if document == self.document {
            return false;
        }
        self.unfitted.get_or_insert(self.undo.len());
        self.undo
            .push(std::mem::replace(&mut self.document, document));
        self.redo.clear();
        self.crop = None;
        true
    }

    /// `fit` completes each new commit, given the document before it: one event can make two.
    pub fn fit(&mut self, fit: impl Fn(&mut Document, &Document)) {
        let first = self.unfitted.take().unwrap_or(self.undo.len());
        for before in first..self.undo.len() {
            let (done, rest) = self.undo.split_at_mut(before + 1);
            let document = rest.first_mut().unwrap_or(&mut self.document);
            fit(document, &done[before]);
        }
    }

    pub fn mark_crop(&mut self) {
        self.crop = Some(self.undo.len());
    }

    pub fn forget_crop(&mut self) {
        self.crop = None;
    }

    pub fn at_crop(&self) -> bool {
        self.crop == Some(self.undo.len())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo
            .push(std::mem::replace(&mut self.document, previous));
        self.unfitted = None;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.document, next));
        self.unfitted = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::recording::{Op, RecordingCanvas};

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PixelRect {
        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    fn output(document: &Document, image: Image) -> Image {
        let mut canvas = RecordingCanvas::default();
        document.paint_output(&mut canvas, &mut Source::new(image));
        let mut images = canvas.0.into_iter().filter_map(|op| match op {
            Op::Image(image, ..) => Some(image),
            _ => None,
        });
        let image = images.next().expect("output pixels");
        assert!(
            images.next().is_none(),
            "multiple output layers carry pixels"
        );
        image
    }

    fn redaction(area: PixelRect, look: RedactLook) -> Annotation {
        Annotation {
            shape: Shape::Redact { area, look },
            style: Style {
                color: PALETTE[0],
                width: 4.0,
                dashed: false,
                opacity: OPAQUE,
            },
            cut: false,
        }
    }

    #[test]
    fn output_carries_nothing_of_redacted_or_cropped_pixels() {
        let size = rect(0, 0, 16, 16).size();
        let crop = rect(2, 2, 12, 12);
        let hidden = [rect(0, 1, 5, 6), rect(3, 4, 5, 8), rect(4, 6, 2, 2)];
        let capture = |secret| {
            let pixels = (0..256).flat_map(|i| {
                let at = Point::new(f64::from(i % 16), f64::from(i / 16));
                let covered = !Rect::from(crop).contains(at)
                    || hidden.iter().any(|area| Rect::from(*area).contains(at));
                let shade = if covered { secret } else { 200 };
                [shade, shade, shade, 255]
            });
            Image::new(size, pixels.collect())
        };
        let looks = [RedactLook::Blur, RedactLook::Mosaic, RedactLook::Solid];
        let sizes = [(7, 9), (48, 48), (60, 8)].map(|(width, height)| rect(0, 0, width, height));
        for (look, output_size) in looks
            .into_iter()
            .flat_map(|look| sizes.map(|size| (look, size.size())))
        {
            let document = Document {
                annotations: hidden.map(|area| redaction(area, look)).into(),
                crop: Some(crop),
                canvas: None,
                output_size: Some(output_size),
            };
            let a = output(&document, capture(3));
            let b = output(&document, capture(255));
            assert!(a == b, "{look:?} carries hidden pixels");
            assert_eq!(a.size, crop.size());
            let shown = |secret| {
                let mut canvas = RecordingCanvas::default();
                let showing = Showing::output(crop);
                let mut source = Source::new(capture(secret));
                document.paint(&mut canvas, &mut source, Sampling::Smooth, &showing);
                canvas.0
            };
            assert!(shown(3) == shown(255), "{look:?} shows hidden pixels");
            assert_eq!(&a.pixels[a.pixels.len() - 4..], &[200, 200, 200, 255]);
        }
    }

    #[test]
    fn a_larger_canvas_shows_nothing_of_what_was_cropped_away() {
        let size = rect(0, 0, 16, 16).size();
        let crop = rect(4, 4, 8, 8);
        let mark = |shape| Annotation {
            shape,
            style: Style {
                color: PALETTE[0],
                width: 2.0,
                dashed: false,
                opacity: OPAQUE,
            },
            cut: false,
        };
        let line = |from: (f64, f64), to: (f64, f64)| {
            mark(Shape::Line {
                from: Point::new(from.0, from.1),
                to: Point::new(to.0, to.1),
            })
        };
        let text = RecordingCanvas::default();
        // One half of the first line is cropped away; the second is drawn over the same place.
        let before = Document {
            annotations: vec![line((6.0, 6.0), (14.0, 6.0))],
            ..Document::default()
        };
        let mut document = Document {
            crop: Some(crop),
            ..before.clone()
        };
        document.fit_canvas(&before, size, 1.0, &text);
        assert_eq!(document.canvas(size), crop);
        let cropped = document.clone();
        document.annotations.push(line((8.0, 8.0), (15.0, 8.0)));
        document.fit_canvas(&cropped, size, 1.0, &text);
        assert_eq!(document.canvas(size), rect(4, 4, 13, 8));

        let painted = |secret| {
            let pixels = (0..256).flat_map(|i| {
                let at = Point::new(f64::from(i % 16), f64::from(i / 16));
                let shade = if Rect::from(crop).contains(at) {
                    200
                } else {
                    secret
                };
                [shade, shade, shade, 255]
            });
            let mut canvas = RecordingCanvas::default();
            let image = Image::new(size, pixels.collect());
            document.paint_output(&mut canvas, &mut Source::new(image));
            canvas.0
        };
        let ops = painted(3);
        assert!(ops == painted(255), "carries cropped pixels");
        let shown = |op: &Op| matches!(op, Op::Image(image, at, _) if image.size == crop.size() && *at == crop.into());
        assert_eq!(ops.iter().filter(|op| shown(op)).count(), 1);
        let stroke = ops
            .iter()
            .position(|op| matches!(op, Op::Stroke(..)))
            .unwrap();
        assert_eq!(
            ops[stroke - 1],
            Op::Clip(Path::rect(crop.into())),
            "the cropped line"
        );
    }

    #[test]
    fn a_redaction_covers_in_full_whatever_its_opacity() {
        let size = rect(0, 0, 16, 16).size();
        let area = rect(4, 4, 8, 8);
        for look in [RedactLook::Blur, RedactLook::Mosaic, RedactLook::Solid] {
            let painted = |opacity| {
                let mut annotation = redaction(area, look);
                annotation.style.opacity = opacity;
                let document = Document {
                    annotations: vec![annotation],
                    ..Document::default()
                };
                let mut source = Source::new(Image::new(size, [9, 9, 9, 255].repeat(256)));
                let mut canvas = RecordingCanvas::default();
                document.paint_output(&mut canvas, &mut source);
                let showing = Showing::output(whole(size));
                document.paint(&mut canvas, &mut source, Sampling::Smooth, &showing);
                canvas.0
            };
            assert!(painted(10) == painted(100), "{look:?} can be seen through");
        }
    }

    #[test]
    fn redaction_does_not_sample_transparent_pixels() {
        let visible = PixelRect {
            x: 0,
            y: 0,
            width: 9,
            height: 9,
        };
        let area = PixelRect {
            x: 1,
            y: 1,
            width: 7,
            height: 7,
        };
        let mut pixels = vec![0; 9 * 9 * 4];
        let clean = (4 * 9 + 8) * 4;
        pixels[clean..clean + 4].fill(255);
        let image = Image::new(visible.size(), pixels);
        for look in [RedactLook::Blur, RedactLook::Mosaic] {
            let cover = &covers(&image, &[(area, look)], visible)[0];
            assert!(cover.cells.pixels.as_chunks::<4>().0.iter().all(|pixel| {
                pixel[..3].iter().all(|&channel| channel >= 224) && pixel[3] == 255
            }));
        }
    }

    #[test]
    fn redaction_without_clean_pixels_is_solid() {
        let size = rect(0, 0, 8, 8).size();
        let document = Document {
            annotations: vec![
                redaction(rect(0, 0, 8, 6), RedactLook::Mosaic),
                redaction(rect(0, 4, 8, 8), RedactLook::Blur),
            ],
            ..Document::default()
        };
        let image = output(&document, Image::new(size, [9, 9, 9, 255].repeat(64)));
        assert_eq!(*image.pixels, [0x20, 0x20, 0x20, 255].repeat(64));
    }

    #[test]
    fn the_largest_output_is_one_in_whole_pixels() {
        let full = rect(0, 0, 400, 200).size();
        assert_eq!(longest_beside(6002, full), 9996);
        assert_eq!(longest_beside(11000, full), 5454);
        assert_eq!(longest_beside(1, full), MAX_OUTPUT);
        for (width, height) in [
            (9997.0, 6002.0),
            (7745.6, 7745.6),
            (1.0, 20000.0),
            (1e9, 1e9),
        ] {
            let (size, limited) = allowed(width, height, full);
            assert!(limited, "{size:?}");
            assert!(u64::from(size.width) * u64::from(size.height) <= MAX_PIXELS);
            assert!(size.width.max(size.height) <= MAX_OUTPUT);
        }
        let huge = rect(0, 0, 20000, 9000).size();
        assert_eq!(allowed(20000.0, 9000.0, huge), (huge, false));
    }

    #[test]
    fn a_stretched_redaction_is_not_hit_beside_it() {
        let mark = redaction(rect(100, 100, 50, 50), RedactLook::Solid);
        let size = |width, height| rect(0, 0, width, height).size();
        let stretch = Stretch::between(size(400, 200), size(1600, 200));
        let hit = |x| {
            mark.hit(
                Point::new(x, 120.0),
                4.0,
                stretch,
                &RecordingCanvas::default(),
            )
        };
        assert!(hit(99.5) && !hit(98.0) && hit(150.5) && !hit(152.0));
    }

    #[test]
    fn undo_walks_commits_and_a_new_commit_drops_redo() {
        let step = |n: u32| Document {
            output_size: Some(PixelSize {
                width: n,
                height: n,
            }),
            ..Document::default()
        };
        let mut edits = Edits::new(step(0));
        assert!(!edits.commit(step(0)));
        assert!(!edits.undo());
        assert!(edits.commit(step(1)) && edits.commit(step(2)));
        assert!(edits.undo() && edits.undo() && !edits.undo());
        assert_eq!(*edits.document(), step(0));
        assert!(edits.redo());
        assert_eq!(*edits.document(), step(1));
        assert!(edits.commit(step(3)) && !edits.redo());
        assert!(edits.undo());
        assert_eq!(*edits.document(), step(1));
    }
}
