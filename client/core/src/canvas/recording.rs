use super::{Canvas, Color, Font, Image, Outline, Path, Sampling, Stroke, TextMeasure};
use crate::geometry::{Point, Rect, Size, Transform};

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Fill(Path, Color),
    Stroke(Path, Stroke, Color),
    Image(Image, Rect, Sampling),
    Text(String, Font, Point, Color, Option<Outline>),
    Clip(Path),
    Transform(Transform),
    Turn(Point),
    Save,
    Restore,
    BeginGroup(Rect, f64),
    EndGroup,
}

/// Every character is half the font size wide.
#[derive(Default)]
pub struct RecordingCanvas(pub Vec<Op>);

impl TextMeasure for RecordingCanvas {
    fn ink(&self, text: &str, font: Font) -> Rect {
        let size = self.measure(text, font);
        Rect::new(0.0, 0.0, size.width, size.height)
    }

    fn measure(&self, text: &str, font: Font) -> Size {
        Size {
            width: text.chars().count() as f64 * font.size / 2.0,
            height: font.size,
        }
    }
}

impl Canvas for RecordingCanvas {
    fn fill(&mut self, path: &Path, color: Color) {
        self.0.push(Op::Fill(path.clone(), color));
    }

    fn stroke(&mut self, path: &Path, stroke: Stroke, color: Color) {
        self.0.push(Op::Stroke(path.clone(), stroke, color));
    }

    fn image(&mut self, image: &Image, to: Rect, sampling: Sampling) {
        self.0.push(Op::Image(image.clone(), to, sampling));
    }

    fn text(&mut self, text: &str, font: Font, at: Point, color: Color, outline: Option<Outline>) {
        self.0.push(Op::Text(text.into(), font, at, color, outline));
    }

    fn clip(&mut self, path: &Path) {
        self.0.push(Op::Clip(path.clone()));
    }

    fn transform(&mut self, transform: Transform) {
        self.0.push(Op::Transform(transform));
    }

    fn turn(&mut self, at: Point) {
        self.0.push(Op::Turn(at));
    }

    fn save(&mut self) {
        self.0.push(Op::Save);
    }

    fn restore(&mut self) {
        self.0.push(Op::Restore);
    }

    fn begin_group(&mut self, area: Rect, opacity: f64) {
        self.0.push(Op::BeginGroup(area, opacity));
    }

    fn end_group(&mut self) {
        self.0.push(Op::EndGroup);
    }
}
