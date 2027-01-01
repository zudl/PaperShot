//! Lines in a 16 × 16 box.

use super::Part;
use crate::canvas::{Path, Segment};
use crate::document::RedactLook;
use crate::geometry::{Point, Rect};
use crate::tools::{Fill, ToolStyle};

fn lines(strokes: &[&[(f64, f64)]]) -> Path {
    let line = |points: &&[(f64, f64)]| {
        let points: Vec<_> = points.iter().map(|&(x, y)| Point::new(x, y)).collect();
        Path::polyline(&points).0
    };
    Path(strokes.iter().flat_map(line).collect())
}

fn all(paths: impl IntoIterator<Item = Path>) -> Path {
    Path(paths.into_iter().flat_map(|path| path.0).collect())
}

fn frame(x: f64, y: f64, width: f64, height: f64) -> Path {
    Path::rounded_rect(Rect::new(x, y, width, height), 1.5)
}

fn circle(x: f64, y: f64, radius: f64) -> Path {
    Path::ellipse(Rect::new(x, y, 0.0, 0.0).inset(-radius))
}

/// Close enough lines to look filled.
fn solid(area: Rect) -> Path {
    let half = area.width.min(area.height) / 2.0;
    let insets = [0.0, 1.2, 2.4, 3.6, 4.4].into_iter();
    all(insets
        .filter(|by| *by < half)
        .map(|by| Path::rect(area.inset(by))))
}

fn curve(from: (f64, f64), a: (f64, f64), b: (f64, f64), to: (f64, f64)) -> Path {
    let p = |(x, y)| Point::new(x, y);
    Path(vec![
        Segment::Move(p(from)),
        Segment::Cubic(p(a), p(b), p(to)),
    ])
}

pub fn of(part: Part, style: &ToolStyle) -> Path {
    match part {
        Part::Action(id) => action(id),
        Part::Dashed => lines(&[
            &[(1.5, 8.0), (3.5, 8.0)],
            &[(7.0, 8.0), (9.0, 8.0)],
            &[(12.5, 8.0), (14.5, 8.0)],
        ]),
        Part::Fill => fill(style.fill),
        Part::Look => look(style.redact),
        Part::WholeCapture => action("close"),
        Part::ApplyCrop
        | Part::Palette
        | Part::Size
        | Part::Lock
        | Part::Percent(_)
        | Part::Colour(_)
        | Part::Caption(_)
        | Part::Field(_)
        | Part::Opacity
        | Part::Percentage
        | Part::Width => Path::default(),
    }
}

fn fill(fill: Fill) -> Path {
    match fill {
        Fill::Outline => frame(2.5, 3.5, 11.0, 9.0),
        Fill::Filled => solid(Rect::new(2.5, 3.5, 11.0, 9.0)),
        Fill::Spotlight => all([
            frame(5.0, 5.5, 6.0, 5.0),
            lines(&[
                &[(1.5, 5.0), (5.0, 1.5)],
                &[(11.0, 1.5), (14.5, 5.0)],
                &[(1.5, 11.0), (5.0, 14.5)],
                &[(11.0, 14.5), (14.5, 11.0)],
            ]),
        ]),
    }
}

pub fn lock(open: bool) -> Path {
    let p = Point::new;
    // Open, the shackle is turned out beside the body.
    let (body, left, end) = if open {
        (1.0, 8.2, 6.2)
    } else {
        (3.5, 5.3, 7.0)
    };
    let right = left + 5.4;
    all([
        frame(body, 7.0, 9.0, 6.5),
        Path(vec![
            Segment::Move(p(left, 7.0)),
            Segment::Line(p(left, 4.9)),
            Segment::Cubic(p(left, 1.4), p(right, 1.4), p(right, 4.9)),
            Segment::Line(p(right, end)),
        ]),
    ])
}

fn look(look: RedactLook) -> Path {
    match look {
        RedactLook::Blur => all([lines(&[
            &[(2.5, 4.5), (13.5, 4.5)],
            &[(4.5, 8.0), (11.5, 8.0)],
            &[(2.5, 11.5), (13.5, 11.5)],
        ])]),
        RedactLook::Mosaic => all([
            solid(Rect::new(2.5, 2.5, 4.0, 4.0)),
            solid(Rect::new(9.5, 9.5, 4.0, 4.0)),
            frame(2.5, 2.5, 11.0, 11.0),
        ]),
        RedactLook::Solid => solid(Rect::new(2.5, 3.5, 11.0, 9.0)),
    }
}

fn cloud() -> Path {
    let p = Point::new;
    Path(vec![
        Segment::Move(p(4.4, 13.0)),
        Segment::Cubic(p(0.4, 12.9), p(0.0, 7.2), p(3.8, 6.6)),
        Segment::Cubic(p(4.6, 1.7), p(11.4, 1.4), p(12.4, 6.6)),
        Segment::Cubic(p(15.8, 6.8), p(15.6, 12.9), p(12.2, 13.0)),
        Segment::Close,
    ])
}

pub(crate) fn action(id: &str) -> Path {
    match id {
        // Close enough lines to look filled.
        "play" => lines(&[
            &[
                (4.5, 2.8),
                (13.0, 8.0),
                (4.5, 13.2),
                (4.5, 2.8),
                (13.0, 8.0),
            ],
            &[(5.7, 5.0), (10.7, 8.0), (5.7, 11.0), (5.7, 5.0)],
            &[(6.9, 7.1), (8.4, 8.0), (6.9, 8.9), (6.9, 7.1)],
        ]),
        "pause" => lines(&[&[(5.5, 3.5), (5.5, 12.5)], &[(10.5, 3.5), (10.5, 12.5)]]),
        "mark.local" => all([
            frame(1.5, 2.5, 13.0, 8.5),
            lines(&[&[(8.0, 11.0), (8.0, 13.5)], &[(5.0, 13.5), (11.0, 13.5)]]),
        ]),
        "mark.cloud" => cloud(),
        "mark.both" => all([cloud(), lines(&[&[(5.6, 9.0), (7.4, 10.8), (10.6, 7.2)]])]),
        "delete" => all([lines(&[
            &[(2.5, 4.5), (13.5, 4.5)],
            &[(6.0, 4.5), (6.0, 2.5), (10.0, 2.5), (10.0, 4.5)],
            &[(4.0, 4.5), (4.6, 13.5), (11.4, 13.5), (12.0, 4.5)],
            &[(6.7, 7.0), (6.8, 11.0)],
            &[(9.3, 7.0), (9.2, 11.0)],
        ])]),
        "library.open" => {
            all([(2.5, 2.5), (9.5, 2.5), (2.5, 9.5), (9.5, 9.5)]
                .map(|(x, y)| frame(x, y, 4.0, 4.0)))
        }
        "close" => lines(&[&[(4.0, 4.0), (12.0, 12.0)], &[(12.0, 4.0), (4.0, 12.0)]]),
        "more" => all([3.0, 8.0, 13.0].map(|x| circle(x, 8.0, 0.45))),
        "keep" => {
            let mut mark = lines(&[&[
                (4.5, 2.5),
                (11.5, 2.5),
                (11.5, 13.5),
                (8.0, 10.6),
                (4.5, 13.5),
            ]]);
            mark.0.push(Segment::Close);
            mark
        }
        "mark.tick" => lines(&[&[(3.0, 8.5), (6.5, 12.0), (13.0, 4.5)]]),
        "edit.arrow" => lines(&[
            &[(2.5, 13.5), (8.4, 6.4), (9.6, 7.6), (2.5, 13.5)],
            &[(13.5, 2.5), (6.6, 4.6), (11.4, 9.4), (13.5, 2.5)],
            &[
                (11.9, 4.1),
                (8.9, 5.0),
                (11.0, 7.1),
                (11.9, 4.1),
                (10.6, 5.4),
            ],
        ]),
        "edit.rectangle" => frame(2.0, 3.0, 12.0, 10.0),
        "edit.line" => lines(&[&[(3.0, 13.0), (13.0, 3.0)]]),
        "edit.ellipse" => Path::ellipse(Rect::new(1.5, 3.0, 13.0, 10.0)),
        "edit.pen" => curve((2.0, 11.0), (6.0, -2.0), (8.5, 20.0), (14.0, 4.5)),
        "edit.label" => lines(&[
            &[(3.0, 5.0), (3.0, 3.0), (13.0, 3.0), (13.0, 5.0)],
            &[(8.0, 3.0), (8.0, 13.5)],
        ]),
        "edit.labelWithArrow" => lines(&[
            &[(1.5, 3.5), (1.5, 2.0), (8.5, 2.0), (8.5, 3.5)],
            &[(5.0, 2.0), (5.0, 9.0)],
            &[(7.5, 7.5), (10.4, 11.2), (11.2, 10.4), (7.5, 7.5)],
            &[(14.5, 14.5), (12.8, 9.4), (9.4, 12.8), (14.5, 14.5)],
            &[(13.0, 13.0), (12.2, 11.0), (11.0, 12.2), (13.0, 13.0)],
        ]),
        "edit.redact" => {
            let mut drop = curve((8.0, 1.5), (8.0, 1.5), (3.5, 6.5), (3.5, 9.7));
            let p = Point::new;
            drop.0.extend([
                Segment::Cubic(p(3.5, 12.4), p(5.5, 14.3), p(8.0, 14.3)),
                Segment::Cubic(p(10.5, 14.3), p(12.5, 12.4), p(12.5, 9.7)),
                Segment::Cubic(p(12.5, 6.5), p(8.0, 1.5), p(8.0, 1.5)),
                Segment::Close,
            ]);
            drop
        }
        "edit.select" => {
            let mut arrow =
                lines(&[&[(3.5, 2.0), (13.0, 9.0), (8.5, 9.8), (6.0, 13.5), (3.5, 2.0)]]);
            arrow.0.push(Segment::Close);
            arrow
        }
        "edit.highlighter" => lines(&[
            &[
                (5.0, 8.5),
                (10.5, 2.5),
                (13.5, 5.5),
                (8.0, 11.0),
                (5.0, 8.5),
            ],
            &[(5.0, 8.5), (4.0, 11.5), (8.0, 11.0)],
            &[(2.0, 14.0), (14.0, 14.0)],
        ]),
        "edit.steps" => all([
            circle(8.0, 8.0, 6.0),
            lines(&[&[(6.8, 6.2), (8.3, 5.0), (8.3, 11.0)]]),
        ]),
        "edit.crop" => lines(&[
            &[(4.5, 1.5), (4.5, 11.5), (14.5, 11.5)],
            &[(1.5, 4.5), (11.5, 4.5), (11.5, 14.5)],
        ]),
        "edit.undo" => all([
            lines(&[&[(5.5, 2.5), (2.5, 5.5), (5.5, 8.5)]]),
            curve((2.5, 5.5), (16.0, 4.5), (16.0, 13.5), (6.5, 13.0)),
        ]),
        "edit.redo" => all([
            lines(&[&[(10.5, 2.5), (13.5, 5.5), (10.5, 8.5)]]),
            curve((13.5, 5.5), (0.0, 4.5), (0.0, 13.5), (9.5, 13.0)),
        ]),
        "edit.save" => lines(&[
            &[(8.0, 2.0), (8.0, 10.0)],
            &[(4.5, 6.5), (8.0, 10.0), (11.5, 6.5)],
            &[(2.5, 11.0), (2.5, 13.5), (13.5, 13.5), (13.5, 11.0)],
        ]),
        "edit.upload" => lines(&[
            &[(8.0, 10.0), (8.0, 2.0)],
            &[(4.5, 5.5), (8.0, 2.0), (11.5, 5.5)],
            &[(2.5, 11.0), (2.5, 13.5), (13.5, 13.5), (13.5, 11.0)],
        ]),
        _ => Path::default(),
    }
}
