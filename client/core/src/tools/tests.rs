use super::*;
use crate::canvas::Image;
use crate::canvas::recording::{Op, RecordingCanvas};
use crate::document::in_points;
use crate::event::Modifiers;

const SIZE: PixelSize = PixelSize {
    width: 400,
    height: 300,
};
const PLAIN: Modifiers = Modifiers {
    shift: false,
    control: false,
    alt: false,
    meta: false,
};

type Effects = Vec<Effect<()>>;

fn annotator(tool: Tool) -> Annotator {
    let mut annotator = Annotator::new(
        Platform::Mac,
        SIZE,
        Document::default(),
        ToolSettings::default(),
    );
    annotator.set_tool::<()>(tool);
    annotator
}

fn p(x: f64, y: f64) -> Point {
    Point::new(x, y)
}

impl Annotator {
    fn send(&mut self, event: Event) -> Effects {
        self.event(&event, &RecordingCanvas::default())
    }

    fn down(&mut self, at: Point, clicks: u32, modifiers: Modifiers) {
        self.send(Event::PointerDown {
            at,
            button: Button::Primary,
            clicks,
            modifiers,
        });
    }

    fn up(&mut self, at: Point, modifiers: Modifiers) -> Effects {
        self.send(Event::PointerUp {
            at,
            button: Button::Primary,
            modifiers,
        })
    }

    fn drag_to(&mut self, from: Point, to: Point, modifiers: Modifiers) -> Effects {
        self.down(from, 1, modifiers);
        let middle = p((from.x + to.x) / 2.0, (from.y + to.y) / 2.0);
        self.send(Event::PointerMove {
            at: middle,
            modifiers,
        });
        self.up(to, modifiers)
    }
}

#[test]
fn undoing_a_crop_gives_its_tool_back_unless_something_was_done_since() {
    let crop = |session: &mut Annotator| {
        session.set_tool::<()>(Tool::Crop);
        session.drag_to(p(100.0, 100.0), p(250.0, 200.0), PLAIN);
        assert_eq!(session.tool(), Tool::Rectangle);
    };
    let mut session = annotator(Tool::Rectangle);
    crop(&mut session);
    let cropped = session.shown();
    session.undo::<()>();
    assert_eq!(session.tool(), Tool::Crop);
    assert_eq!(session.shown(), session.whole());
    session.redo::<()>();
    assert_eq!(
        (session.tool(), session.shown()),
        (Tool::Rectangle, cropped)
    );

    session.drag_to(p(120.0, 120.0), p(160.0, 160.0), PLAIN);
    session.undo::<()>();
    session.undo::<()>();
    assert_eq!(session.document().crop, None);
    assert_eq!(session.tool(), Tool::Rectangle, "drawn since");

    crop(&mut session);
    session.set_tool::<()>(Tool::Arrow);
    session.undo::<()>();
    assert_eq!(session.tool(), Tool::Arrow, "chosen since");
}

#[test]
fn a_capture_in_points_stays_so_through_crops_and_has_no_larger_state() {
    let text = RecordingCanvas::default();
    for (capture, points, crop, cropped) in [
        (
            pixels(401, 301),
            pixels(200, 150),
            pixels(5, 7),
            pixels(2, 3),
        ),
        (
            pixels(400, 300),
            pixels(200, 150),
            pixels(1, 100),
            pixels(1, 50),
        ),
    ] {
        let document = Document {
            output_size: in_points(capture, 2.0),
            ..Document::default()
        };
        let settings = ToolSettings::default();
        let mut session = Annotator::new(Platform::Mac, capture, document, settings);
        assert_eq!(session.output_size(), points);
        session.set_crop::<()>(PixelRect {
            x: 9,
            y: 9,
            width: crop.width,
            height: crop.height,
        });
        session.apply_crop::<()>();
        session.fit_canvas(&text);
        assert_eq!(session.output_size(), cropped);
        session.clear_crop::<()>();
        session.fit_canvas(&text);
        assert_eq!(session.output_size(), points);
        while session.can_undo() {
            session.undo::<()>();
        }
        assert_eq!(session.output_size(), points);
    }

    let settings = ToolSettings::default();
    let document = Document::default();
    let mut session = Annotator::new(Platform::Mac, pixels(401, 301), document, settings);
    session.resize_side::<()>(true, 200);
    session.commit_size();
    session.fit_canvas(&text);
    assert_eq!(session.output_size(), pixels(200, 150));
}

fn pixels(width: u32, height: u32) -> PixelSize {
    PixelSize { width, height }
}

#[test]
fn the_canvas_follows_the_marks_and_leaves_the_capture_as_it_is() {
    let text = RecordingCanvas::default();
    let mut session = annotator(Tool::Line);
    let draw = |session: &mut Annotator, from, to| {
        session.drag_to(from, to, PLAIN);
        session.fit_canvas(&text);
        session.document().canvas(SIZE)
    };
    let whole = whole(SIZE);
    assert_eq!(draw(&mut session, p(0.0, 10.0), p(400.0, 10.0)), whole);
    session.resize::<()>(Wanted::Width(200));
    session.fit_canvas(&text);
    let small = session.document().clone();

    // 2 of half the stroke and 8 of the margin.
    let wide = draw(&mut session, p(300.0, 100.0), p(490.0, 100.0));
    assert_eq!((wide.x, wide.y), (0, 0));
    assert_eq!((wide.width, wide.height), (500, 300));
    let output = session.document().output_size(SIZE);
    assert_eq!((output.width, output.height), (250, 150), "the same scale");
    let image = Image::new(SIZE, [9, 9, 9, 255].repeat(400 * 300));
    let mut painted = RecordingCanvas::default();
    let mut source = Source::new(image.clone());
    session.document().paint_output(&mut painted, &mut source);
    let same =
        |op: &Op| matches!(op, Op::Image(pixels, at, _) if *pixels == image && *at == whole.into());
    assert!(painted.0.iter().any(same), "pixel for pixel, in its place");

    let widened = session.document().clone();
    session.undo::<()>();
    session.fit_canvas(&text);
    assert_eq!(*session.document(), small);
    session.redo::<()>();
    assert_eq!(*session.document(), widened);
    session.set_tool::<()>(Tool::Select);
    session.drag_to(p(400.0, 100.0), p(300.0, 100.0), PLAIN);
    session.fit_canvas(&text);
    assert_eq!(session.document().canvas, None, "back inside");
    assert_eq!(session.document().output_size, small.output_size);
}

#[test]
fn a_selected_outline_moves_by_its_inside_and_a_click_there_deselects() {
    let mut session = annotator(Tool::Rectangle);
    session.drag_to(p(100.0, 100.0), p(200.0, 180.0), PLAIN);
    let drawn = session.document().clone();
    session.down(p(150.0, 140.0), 1, PLAIN);
    session.up(p(150.0, 140.0), PLAIN);
    assert_eq!(*session.document(), drawn);
    assert!(session.selection.is_empty());

    // Not selected, its inside is empty.
    session.drag_to(p(130.0, 120.0), p(160.0, 150.0), PLAIN);
    assert_eq!(session.document().annotations.len(), 2);
    session.undo::<()>();
    session.selection = vec![0];
    session.drag_to(p(150.0, 140.0), p(180.0, 160.0), PLAIN);
    let Shape::Rectangle { rect, .. } = session.document().annotations[0].shape else {
        panic!("another shape");
    };
    assert_eq!(rect, Rect::new(130.0, 120.0, 100.0, 80.0));
    session.undo::<()>();
    assert_eq!(*session.document(), drawn);
}

#[test]
fn option_in_the_middle_of_a_drag_centres_the_shape() {
    let alt = Modifiers { alt: true, ..PLAIN };
    let both = Modifiers { shift: true, ..alt };
    let mut session = annotator(Tool::Redact);
    session.down(p(100.0, 60.0), 1, PLAIN);
    session.send(Event::PointerMove {
        at: p(180.0, 90.0),
        modifiers: PLAIN,
    });
    let area = |session: &Annotator| {
        let Shape::Redact { area, .. } = session.document().annotations[0].shape else {
            panic!("another shape");
        };
        Rect::from(area)
    };
    assert_eq!(area(&session), Rect::new(100.0, 60.0, 80.0, 30.0));
    session.send(Event::Modifiers(alt));
    assert_eq!(area(&session), Rect::new(20.0, 30.0, 160.0, 60.0));
    session.send(Event::Modifiers(both));
    assert_eq!(area(&session), Rect::new(40.0, 0.0, 120.0, 120.0));
    session.up(p(180.0, 90.0), alt);
    session.drag_to(p(180.0, 60.0), p(170.0, 60.0), alt);
    assert_eq!(area(&session), Rect::new(30.0, 30.0, 140.0, 60.0));
}

fn line(from: Point, to: Point) -> Annotation {
    Annotation {
        shape: Shape::Line { from, to },
        style: Style {
            color: PALETTE[0],
            width: 4.0,
            dashed: false,
            opacity: 100,
        },
        cut: false,
    }
}

/// As the overlay hands it over: only the pixels are cut to the selection.
#[test]
fn a_mark_outside_the_selection_of_the_overlay_stays_out() {
    let mut session = annotator(Tool::Select);
    let below = line(p(50.0, 350.0), p(350.0, 350.0));
    session.edits = Edits::new(Document {
        annotations: vec![below],
        ..Document::default()
    });
    session.resize::<()>(Wanted::Width(200));
    session.finish_text::<()>();
    session.fit_canvas(&RecordingCanvas::default());
    assert_eq!(session.document().canvas(SIZE), whole(SIZE));
}

#[test]
fn a_cropped_mark_cannot_be_dragged_back_unseen() {
    let text = RecordingCanvas::default();
    let mut session = annotator(Tool::Line);
    let hidden = line(p(50.0, 250.0), p(350.0, 250.0));
    let before = Document {
        annotations: vec![hidden.clone()],
        ..Document::default()
    };
    let mut cropped = Document {
        crop: Some(PixelRect {
            x: 0,
            y: 0,
            width: 400,
            height: 200,
        }),
        ..before.clone()
    };
    cropped.fit_canvas(&before, SIZE, 8.0, &text);
    session.edits = Edits::new(cropped);
    session.drag_to(p(20.0, 100.0), p(20.0, 280.0), PLAIN);
    session.fit_canvas(&text);
    for area in [p(50.0, 270.0), p(380.0, 290.0)] {
        session.set_tool::<()>(Tool::Select);
        session.drag_to(p(60.0, 250.0), area, PLAIN);
        session.drag_to(p(60.0, 250.0), p(60.0, 270.0), PLAIN);
        session.fit_canvas(&text);
        let kept = &session.document().annotations[0];
        assert_eq!((&kept.shape, kept.cut), (&hidden.shape, true));
    }
}

#[test]
fn tool_settings_survive_a_restart() {
    let mut before = annotator(Tool::Rectangle);
    let change = |style: &mut ToolStyle| {
        style.color = Color::rgb(1, 2, 3);
        style.fill = Fill::Spotlight;
        style.step_width(true);
    };
    before.restyle::<()>(change, &RecordingCanvas::default());
    let json = serde_json::to_string(before.settings()).unwrap();
    let after: ToolSettings = serde_json::from_str(&json).unwrap();
    assert_eq!(after, *before.settings());
    assert_eq!(after.style(Tool::Line).color, Color::rgb(1, 2, 3));

    let mut session = annotator(Tool::Arrow);
    for (tool, color) in [(Tool::Arrow, PALETTE[2]), (Tool::Rectangle, PALETTE[4])] {
        session.set_tool::<()>(tool);
        session.restyle::<()>(|style| style.color = color, &RecordingCanvas::default());
    }
    assert_eq!(session.settings().style(Tool::Arrow).color, PALETTE[4]);

    // Another colour leaves it; in the file only when it is not full.
    assert!(!json.contains("opacity"));
    session.restyle::<()>(|style| style.opacity = 40, &RecordingCanvas::default());
    session.restyle::<()>(
        |style| style.color = PALETTE[1],
        &RecordingCanvas::default(),
    );
    let opacities = |session: &Annotator| {
        let json = serde_json::to_string(session.settings()).unwrap();
        let loaded: ToolSettings = serde_json::from_str(&json).unwrap();
        [Tool::Pen, Tool::Label, Tool::Highlighter].map(|tool| loaded.style(tool).opacity)
    };
    assert_eq!(opacities(&session), [40; 3]);
}

#[test]
fn two_surfaces_change_the_settings_without_undoing_each_other() {
    let start = ToolSettings::default();
    let mut coloured = annotator(Tool::Arrow);
    let paint = |style: &mut ToolStyle| style.color = Color::rgb(1, 2, 3);
    coloured.restyle::<()>(paint, &RecordingCanvas::default());
    let mut armed = annotator(Tool::Arrow);
    armed.restyle::<()>(|style| style.step_width(true), &RecordingCanvas::default());

    let mut stored = start.clone();
    stored.merge(&[start.clone(), coloured.settings().clone()]);
    stored.merge(&[start.clone(), armed.settings().clone()]);
    assert_eq!(stored.style(Tool::Arrow).color, Color::rgb(1, 2, 3));
    let widths = [&stored, &start].map(|settings| settings.style(Tool::Arrow).width);
    assert!(widths[0] > widths[1]);
}
