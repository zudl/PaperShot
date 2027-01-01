use super::*;
use crate::canvas::recording::RecordingCanvas;
use crate::keymap::Platform;
use crate::tools::Wanted;

const SIZE: PixelSize = PixelSize {
    width: 400,
    height: 300,
};
const NONE: Modifiers = Modifiers {
    shift: false,
    control: false,
    alt: false,
    meta: false,
};
const META: Modifiers = Modifiers { meta: true, ..NONE };

fn area(x: i32, y: i32, width: u32, height: u32) -> PixelRect {
    PixelRect {
        x,
        y,
        width,
        height,
    }
}

struct Test(Overlay);

impl Test {
    fn new(held: Modifiers) -> Self {
        let bounds = area(50, 50, 100, 80);
        let windows = vec![WindowTarget {
            bounds,
            area: bounds,
            id: 0,
        }];
        let pixels = vec![0; (SIZE.width * SIZE.height * 4) as usize];
        let keymap = Rc::new(Keymap::new(Platform::Mac));
        let overlay = Overlay::new(
            Image::new(SIZE, pixels),
            windows,
            Platform::Mac,
            keymap,
            Rc::new(Cell::new(held)),
            None,
            None,
        );
        let mut test = Self(overlay);
        test.send(Event::View(View {
            size: as_size(SIZE),
            scale: 1.0,
            dark: false,
        }));
        test.send(Event::Focus(true));
        test
    }

    fn send(&mut self, event: Event) -> Vec<Effect<Command>> {
        let mut effects = self.0.event(&event, &RecordingCanvas::default());
        effects.retain(|effect| !matches!(effect, Effect::Redraw(_)));
        effects
    }

    fn drag(&mut self, x: f64, y: f64, modifiers: Modifiers) {
        let at = Point::new(x, y);
        self.send(Event::PointerMove { at, modifiers });
    }

    fn press(&mut self, x: f64, y: f64, modifiers: Modifiers) {
        self.send(Event::PointerDown {
            at: Point::new(x, y),
            button: Button::Primary,
            clicks: 1,
            modifiers,
        });
    }

    fn release(&mut self, x: f64, y: f64, modifiers: Modifiers) -> Vec<Effect<Command>> {
        self.send(Event::PointerUp {
            at: Point::new(x, y),
            button: Button::Primary,
            modifiers,
        })
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) -> Vec<Effect<Command>> {
        self.send(Event::KeyDown {
            key,
            repeat: false,
            modifiers,
            sign: None,
        })
    }
}

fn commit(area: PixelRect, window: Option<usize>) -> Vec<Effect<Command>> {
    vec![Effect::Command(Command::Commit { area, window })]
}

#[test]
fn a_click_takes_the_window_under_it_whatever_is_held() {
    let mut test = Test::new(NONE);
    test.press(60.0, 60.0, META);
    assert_eq!(
        test.release(60.0, 60.0, META),
        commit(area(50, 50, 100, 80), Some(0))
    );
}

#[test]
fn option_centres_the_area_once_that_of_the_hotkey_was_let_go() {
    let alt = Modifiers { alt: true, ..NONE };
    let both = Modifiers { shift: true, ..alt };
    let mut test = Test::new(Modifiers { alt: true, ..META });
    test.press(100.0, 200.0, alt);
    test.drag(130.0, 220.0, alt);
    assert_eq!(test.0.area(), Some(area(100, 200, 31, 21)));
    test.send(Event::Modifiers(NONE));
    test.send(Event::Modifiers(alt));
    assert_eq!(test.0.area(), Some(area(70, 180, 61, 41)));
    test.send(Event::Modifiers(both));
    assert_eq!(test.0.area(), Some(area(70, 170, 61, 61)));
    test.send(Event::Modifiers(NONE));
    assert_eq!(test.0.area(), Some(area(100, 200, 31, 21)));

    // 99 pixels are left below, 100 on the left.
    test.drag(390.0, 290.0, alt);
    assert_eq!(test.0.area(), Some(area(0, 110, 201, 181)));
    let square = area(1, 101, 199, 199);
    test.send(Event::Modifiers(both));
    assert_eq!(test.0.area(), Some(square));
    assert_eq!(test.release(390.0, 290.0, both), commit(square, None));
}

#[test]
fn an_annotated_area_is_finished_in_its_own_pixels() {
    let mut test = Test::new(NONE);
    test.0.mode = Mode::Annotate(ToolSettings::default());
    test.press(100.0, 80.0, NONE);
    test.drag(200.0, 160.0, NONE);
    test.release(299.0, 179.0, META);
    test.key(Key::KeyB, NONE);
    test.press(120.0, 100.0, NONE);
    test.drag(140.0, 120.0, NONE);
    test.release(140.0, 120.0, NONE);
    let finished = test.key(Key::Enter, NONE);
    let [
        Effect::Command(Command::Finish {
            area: taken,
            drawn: Drawn { document, .. },
            output,
        }),
    ] = &finished[..]
    else {
        panic!("{finished:?}");
    };
    assert_eq!(*taken, area(100, 80, 200, 100));
    assert_eq!(*output, Output::Copy);
    assert_eq!(document.crop, None);
    let [redaction] = document.annotations.as_slice() else {
        panic!("missing redaction");
    };
    assert_eq!(
        redaction.shape,
        crate::document::Shape::Redact {
            area: area(20, 20, 20, 20),
            look: crate::document::RedactLook::Blur,
        }
    );
}

#[test]
fn a_size_chosen_on_the_overlay_is_not_that_in_points() {
    for (wanted, size) in [(None, Some((101, 51))), (Some(1.0), None)] {
        let mut test = Test::new(NONE);
        (test.0.in_points, test.0.view.scale) = (true, 2.0);
        test.0.mode = Mode::Annotate(ToolSettings::default());
        test.press(101.0, 81.0, NONE);
        test.drag(200.0, 160.0, NONE);
        test.release(300.0, 180.0, NONE);
        if let (Some(scale), Mode::Annotating(session)) = (wanted, &mut test.0.mode) {
            session.annotator.resize::<()>(Wanted::Scale(scale));
        }
        let finished = test.key(Key::Enter, NONE);
        let [
            Effect::Command(Command::Finish {
                area: taken, drawn, ..
            }),
        ] = &finished[..]
        else {
            panic!("{finished:?}");
        };
        let size = size.map(|(width, height)| PixelSize { width, height });
        assert_eq!(*taken, area(100, 80, 202, 102));
        assert_eq!((drawn.document.output_size, drawn.sized), (size, true));
    }
}

#[test]
fn a_drag_with_crop_takes_another_area_and_gives_the_tool_back() {
    let mut test = Test::new(NONE);
    test.0.mode = Mode::Annotate(ToolSettings::default());
    test.press(100.0, 80.0, NONE);
    test.drag(200.0, 160.0, NONE);
    test.release(300.0, 180.0, NONE);
    test.key(Key::KeyC, NONE);
    for (from, to) in [
        ((120.0, 90.0), (220.0, 150.0)),
        ((130.0, 100.0), (180.0, 140.0)),
    ] {
        test.press(from.0, from.1, NONE);
        test.drag(to.0, to.1, NONE);
        test.release(to.0, to.1, NONE);
    }
    let finished = test.key(Key::Enter, NONE);
    let taken = finished.iter().find_map(|effect| match effect {
        Effect::Command(Command::Finish { area, drawn, .. }) => {
            Some((*area, drawn.document.annotations.len()))
        }
        _ => None,
    });
    assert_eq!(taken, Some((area(120, 90, 100, 60), 1)));
}

#[test]
fn escape_ends_the_text_then_the_annotating_and_other_monitors_rest() {
    let mut test = Test::new(NONE);
    test.0.mode = Mode::Annotate(ToolSettings::default());
    test.press(60.0, 60.0, NONE);
    test.release(60.0, 60.0, NONE);
    test.press(65.0, 65.0, NONE);
    test.drag(90.0, 95.0, NONE);
    test.release(90.0, 95.0, NONE);
    test.key(Key::KeyT, NONE);
    test.press(80.0, 80.0, NONE);
    test.release(80.0, 80.0, NONE);
    assert_eq!(test.key(Key::Escape, NONE), [Effect::EditText(None)]);
    let Mode::Annotating(session) = &test.0.mode else {
        panic!("Esc in text must leave the annotated capture open");
    };
    assert_eq!(session.annotator.document().annotations.len(), 1);
    assert_eq!(test.key(Key::Escape, NONE), [Effect::Close]);

    let mut other = Test::new(NONE);
    other.0.rest();
    other.press(60.0, 60.0, NONE);
    assert_eq!(other.release(60.0, 60.0, NONE), []);
    assert_eq!(other.key(Key::Escape, NONE), [Effect::Close]);
}
