use super::*;
use crate::canvas::recording::RecordingCanvas;
use crate::history::Meta;
use crate::toolbar::Part;

const SIZE: PixelSize = PixelSize {
    width: 400,
    height: 200,
};
const NONE: Modifiers = Modifiers {
    shift: false,
    control: false,
    alt: false,
    meta: false,
};
const META: Modifiers = Modifiers { meta: true, ..NONE };

struct Test(Editor, Item);

impl Drop for Test {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.1.output.parent().unwrap());
    }
}

impl Test {
    fn new() -> Self {
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("shot-editor-{}-{count}", std::process::id());
        let directory = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&directory).unwrap();
        let output = directory.join("a.png");
        std::fs::write(&output, "").unwrap();
        let item = Item {
            output,
            meta: Meta::new(1, SIZE),
        };
        let image = Image::new(SIZE, vec![200; 400 * 200 * 4]);
        let mut test = Self(
            Editor::new(
                Platform::Mac,
                Rc::new(Keymap::new(Platform::Mac)),
                image,
                1.0,
                item.clone(),
                ToolSettings::default(),
            ),
            item,
        );
        test.send(Event::View(View {
            size: Size {
                width: 800.0,
                height: 500.0,
            },
            scale: 1.0,
            dark: false,
        }));
        test
    }

    fn send(&mut self, event: Event) -> Vec<Effect<Command>> {
        let mut effects = self.0.event(&event, &RecordingCanvas::default());
        effects.retain(|effect| !matches!(effect, Effect::Redraw(_) | Effect::Cursor(_)));
        effects
    }

    /// The timer after some seconds.
    fn pass(&mut self, seconds: u64) -> Vec<Effect<Command>> {
        let editor = &mut self.0;
        let all = [
            &mut editor.zoom_until,
            &mut editor.strip_until,
            &mut editor.said_until,
        ];
        let waiting = editor.waiting.as_mut().map(|waiting| &mut waiting.at);
        for until in all.into_iter().flatten().chain(waiting) {
            *until -= Duration::from_secs(seconds);
        }
        self.send(Event::Wake)
    }

    fn press(&mut self, at: Point) -> Vec<Effect<Command>> {
        self.send(Event::PointerDown {
            at,
            button: Button::Primary,
            clicks: 1,
            modifiers: NONE,
        })
    }

    fn drag(&mut self, at: Point) -> Vec<Effect<Command>> {
        let modifiers = NONE;
        self.send(Event::PointerMove { at, modifiers })
    }

    fn release(&mut self, at: Point) -> Vec<Effect<Command>> {
        self.send(Event::PointerUp {
            at,
            button: Button::Primary,
            modifiers: NONE,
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

    fn find(&mut self, part: Part) -> Point {
        let rect = |test: &Self| test.0.session.toolbar.rect_of(part);
        if matches!(part, Part::Percent(_)) && rect(self).is_none() {
            self.click(Part::Size);
        }
        if let (Part::Field(field), None) = (part, rect(self)) {
            self.click(match field {
                Field::Colour => Part::Palette,
                _ => Part::Size,
            });
        }
        let rect = rect(self).unwrap_or_else(|| panic!("{part:?} is not shown"));
        Point::new(rect.x + 1.0, rect.y + 1.0)
    }

    fn pull(&mut self, asked: ear::Command) -> Vec<Effect<Command>> {
        self.0.pull(asked, &RecordingCanvas::default())
    }

    fn click(&mut self, part: Part) -> Vec<Effect<Command>> {
        let at = self.find(part);
        let mut effects = self.press(at);
        effects.extend(self.release(at));
        effects
    }

    fn draw(&mut self) {
        self.press(Point::new(300.0, 200.0));
        self.drag(Point::new(340.0, 240.0));
        self.release(Point::new(340.0, 240.0));
        // Not selected: another one at the same place would resize it.
        self.0.session.annotator.escape::<()>();
    }

    fn drawn_width(&self) -> f64 {
        self.document().annotations[0].style.width
    }

    fn answer(&mut self, rev: u64) -> Vec<Effect<Command>> {
        let mut item = self.1.clone();
        (item.meta.rev, item.meta.output_rev) = (rev, rev);
        item.meta.document = self.document().clone();
        self.0.stored(Ok(item))
    }

    fn store(&mut self, document: &Document) -> Vec<Effect<Command>> {
        let mut item = self.1.clone();
        item.meta.document = document.clone();
        self.0.stored(Ok(item))
    }

    fn document(&self) -> &Document {
        self.0.session.annotator.document()
    }
}

fn stored(effects: &[Effect<Command>]) -> Option<(usize, Option<Output>)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Command(Command::Store {
            document, output, ..
        }) => Some((document.annotations.len(), *output)),
        _ => None,
    })
}

#[test]
fn a_redaction_invalidates_an_earlier_upload_before_the_editor_saves() {
    let mut test = Test::new();
    let original = test.document().clone();
    test.send(Event::Perform("edit.upload"));
    test.key(Key::KeyB, NONE);
    test.press(Point::new(300.0, 200.0));
    let changed = test.drag(Point::new(340.0, 240.0));
    assert!(changed.contains(&Effect::Command(Command::Edited)));
    assert_eq!(stored(&changed), None);
    assert!(!test.0.shows(&original));
}

#[test]
fn edits_are_stored_by_themselves_and_shown_as_kept_only_after_the_answer() {
    let wakes = |effects: &[Effect<Command>]| {
        let wakes = |effect: &Effect<Command>| matches!(effect, Effect::WakeAfter(_));
        effects.iter().any(wakes)
    };
    let mut test = Test::new();
    assert!(test.0.title.is_kept());
    assert!(!wakes(&test.pass(9)), "nothing waits");
    test.draw();
    assert!(!test.0.title.is_kept());
    assert_eq!(stored(&test.send(Event::Wake)), None, "too early");

    // A text under way is neither stored nor ended.
    test.key(Key::KeyT, NONE);
    test.press(Point::new(500.0, 200.0));
    test.release(Point::new(500.0, 200.0));
    test.send(Event::Text("half".into()));
    let shown = test.document().clone();
    assert_eq!(shown.annotations.len(), 2);
    assert_eq!(stored(&test.pass(1)), Some((1, None)));
    assert_eq!(*test.document(), shown);

    // Finished while that is written: one at a time.
    test.key(Key::Escape, NONE);
    assert_eq!(stored(&test.pass(9)), None);
    let first = Document {
        annotations: test.document().annotations[..1].to_vec(),
        ..Document::default()
    };
    assert!(wakes(&test.store(&first)));
    assert!(!test.0.title.is_kept());
    assert_eq!(stored(&test.send(Event::Wake)), Some((2, None)));
    assert!(!test.0.title.is_kept());
    test.answer(2);
    assert!(test.0.title.is_kept());
    assert!(!wakes(&test.pass(9)), "nothing waits");

    // Undone while it is written: that may still replace what is there.
    let older = test.document().clone();
    test.key(Key::KeyB, NONE);
    test.draw();
    let newer = test.document().clone();
    test.pass(1);
    test.key(Key::KeyZ, META);
    test.send(Event::Focus(false));
    assert!(!test.0.title.is_kept());
    test.store(&newer);
    assert!(!test.0.title.is_kept());
    test.store(&older);
    assert!(test.0.title.is_kept());
}

#[test]
fn a_step_that_was_not_kept_is_stored_again_after_another_and_a_pan_holds_nothing_back() {
    let redo = Modifiers {
        shift: true,
        ..META
    };
    let failed = Some(Status::Failed("Not saved"));
    let mut test = Test::new();
    test.draw();
    assert_eq!(stored(&test.pass(1)), Some((1, None)));
    test.0.stored(Err("Not saved"));
    assert_eq!(stored(&test.pass(9)), None, "not by itself");
    test.key(Key::KeyZ, META);
    assert_eq!(stored(&test.pass(1)), Some((0, None)));
    test.answer(1);
    test.key(Key::KeyZ, redo);

    test.0
        .zoom_to(4.0, Point::new(400.0, 250.0), &mut Vec::new());
    test.key(Key::Space, NONE);
    test.press(Point::new(400.0, 250.0));
    test.drag(Point::new(420.0, 260.0));
    assert!(test.0.panned.is_some());
    assert_eq!(stored(&test.pass(1)), Some((1, None)));
    test.release(Point::new(420.0, 260.0));
    test.send(Event::KeyUp {
        key: Key::Space,
        modifiers: NONE,
    });

    // The one before the copy fails: the copy has all of it, and says so.
    let copied = test.key(Key::KeyC, META);
    assert_eq!(stored(&copied), Some((1, Some(Output::Copy))));
    test.0.stored(Err("Not saved"));
    assert_eq!(test.0.title.status(), failed.as_ref());
    test.answer(2);
    assert!(!test.0.title.is_lit());
    assert_ne!(test.0.title.status(), failed.as_ref());
    assert!(test.0.title.is_kept());

    // Focus loss tries again what failed, and its success takes the message away.
    test.key(Key::KeyZ, META);
    test.pass(1);
    test.0.stored(Err("Not saved"));
    assert_eq!(stored(&test.send(Event::Focus(false))), Some((0, None)));
    test.answer(3);
    assert_eq!(test.0.title.status(), None);
}

#[test]
fn an_output_asked_for_while_older_edits_are_stored_has_the_last_redaction() {
    let mut test = Test::new();
    test.draw();
    assert_eq!(stored(&test.pass(1)), Some((1, None)));
    let older = test.document().clone();
    test.key(Key::KeyB, NONE);
    test.draw();
    test.pull(ear::Command::Pressed);
    test.pull(ear::Command::Pulled);
    let copied = test.key(Key::KeyC, META);
    assert_eq!(stored(&copied), Some((2, Some(Output::Copy))));

    let drags = |effects: &[Effect<Command>]| {
        let drags = |effect: &Effect<Command>| matches!(effect, Effect::Command(Command::Drag(_)));
        effects.iter().any(drags)
    };
    assert!(!drags(&test.store(&older)));
    assert!(test.0.title.is_lit(), "not copied yet");
    assert!(!drags(&test.answer(2)));
    assert!(drags(&test.answer(2)));
    assert!(!test.0.title.is_lit());
}

#[test]
fn the_native_button_waits_for_the_edits_too() {
    let mut test = Test::new();
    let text = RecordingCanvas::default();
    assert_eq!(test.0.close(&text), [Effect::Close]);
    test.draw();
    test.send(Event::Focus(false));
    let closing = test.0.close(&text);
    assert!(!closing.contains(&Effect::Close));
    assert!(closing.contains(&Effect::Command(Command::Leave)));
    let back = test.0.stored(Err("Not saved"));
    assert!(back.contains(&Effect::Command(Command::Hide(false))));
    assert_eq!(stored(&test.0.close(&text)), Some((1, None)));
    assert_eq!(test.answer(1), [Effect::Close]);
}

#[test]
fn copy_and_close_waits_for_the_copy() {
    let mut test = Test::new();
    let copied = test.key(Key::Enter, NONE);
    assert_eq!(stored(&copied), Some((0, Some(Output::Copy))));
    assert!(!copied.contains(&Effect::Close));
    // Else a paste right after it finds an empty clipboard.
    assert!(!copied.contains(&Effect::Command(Command::Leave)));
    assert_eq!(test.answer(0), [Effect::Close]);

    // The clipboard refuses the image before the history answers.
    let mut test = Test::new();
    assert_eq!(test.0.stay(), [], "not closing");
    test.key(Key::Enter, NONE);
    assert_eq!(test.0.stay(), [Effect::Command(Command::Hide(false))]);
    assert_eq!(test.answer(0), []);
}

/// The answer to a window closed before this one was opened: the file may lack a redaction.
#[test]
fn an_answer_nobody_waits_for_does_not_change_the_file_to_drag() {
    let mut test = Test::new();
    test.answer(7);
    test.pull(ear::Command::Pressed);
    let dragged = test.pull(ear::Command::Pulled);
    let shown = test.1.snapshot().unwrap();
    assert!(dragged.contains(&Effect::Command(Command::Drag(shown))));
}

#[test]
fn an_output_from_a_typed_field_takes_the_value() {
    let mut test = Test::new();
    test.click(Part::Field(Field::Width));
    test.send(Event::Text("200".into()));
    let copied = test.key(Key::KeyC, META);
    let size = copied.iter().find_map(|effect| match effect {
        Effect::Command(Command::Store {
            document, output, ..
        }) => Some((*output, document.output_size.map(|size| size.width))),
        _ => None,
    });
    assert_eq!(size, Some((Some(Output::Copy), Some(200))));
}

#[test]
fn a_drag_waits_for_the_file_with_the_last_edits() {
    let dragged = |effects: &[Effect<Command>]| {
        effects.iter().find_map(|effect| match effect {
            Effect::Command(Command::Drag(file)) => Some(file.clone()),
            _ => None,
        })
    };
    for (kept, released) in [(true, false), (false, false), (true, true)] {
        let mut test = Test::new();
        test.draw();
        let pressed = test.pull(ear::Command::Pressed);
        assert_eq!(stored(&pressed), Some((1, None)));
        let pulled = test.pull(ear::Command::Pulled);
        assert_eq!(dragged(&pulled), None, "not written yet");
        if released {
            test.pull(ear::Command::Released);
        }
        let answer = if kept {
            test.answer(1)
        } else {
            test.0.stored(Err("Not saved"))
        };
        let starts = kept && !released;
        let file = test.1.output.with_file_name("1").join("a.png");
        assert_eq!(dragged(&answer), starts.then_some(file));
        if starts {
            let hidden = Effect::Command(Command::Hide(true));
            assert_eq!(answer.first(), Some(&hidden), "before the drag");
        }
    }
}

#[test]
fn connecting_again_uploads_the_crop_that_waits() {
    let mut test = Test::new();
    test.0.tell(Status::Refused(None));
    let again = test.key(Key::KeyU, META);
    assert!(again.contains(&Effect::Command(Command::Reconnect(None))));
    test.key(Key::KeyC, NONE);
    let crop = PixelRect {
        x: 0,
        y: 0,
        width: 90,
        height: 80,
    };
    test.0.session.annotator.set_crop::<()>(crop);
    let uploaded = test.key(Key::KeyU, META);
    let stored = uploaded.iter().find_map(|effect| match effect {
        Effect::Command(Command::Store {
            document, output, ..
        }) => Some((document.crop, *output)),
        _ => None,
    });
    assert_eq!(stored, Some((Some(crop), Some(Output::Upload))));
}

#[test]
fn a_copy_applies_the_pending_crop_that_focus_loss_did_not_commit() {
    let cropped = |effects: &[Effect<Command>]| {
        effects.iter().find_map(|effect| match effect {
            Effect::Command(Command::Store { document, .. }) => document.crop,
            _ => None,
        })
    };
    let mut test = Test::new();
    test.key(Key::KeyC, NONE);
    test.press(Point::new(300.0, 200.0));
    test.drag(Point::new(400.0, 260.0));
    test.release(Point::new(400.0, 260.0));
    let before = test.document().crop.expect("initial crop");
    assert_eq!(cropped(&test.pass(1)), Some(before));

    test.key(Key::KeyC, NONE);
    let corner = Point::new(
        200.0 + f64::from(before.x) + f64::from(before.width),
        150.0 + f64::from(before.y) + f64::from(before.height),
    );
    test.press(corner);
    let to = Point::new(corner.x + 20.0, corner.y + 10.0);
    test.drag(to);
    test.release(to);
    let away = test.send(Event::Focus(false));
    assert!(cropped(&away).is_none_or(|crop| crop == before));
    assert_eq!(test.document().crop, Some(before));
    test.answer(1);
    assert!(!test.0.title.is_kept());
    let grown = PixelRect {
        width: before.width + 20,
        height: before.height + 10,
        ..before
    };
    assert_eq!(cropped(&test.key(Key::KeyC, META)), Some(grown));
}

#[test]
fn a_dragged_width_shows_at_once_and_is_kept_once() {
    let mut test = Test::new();
    test.press(Point::new(300.0, 200.0));
    test.drag(Point::new(340.0, 240.0));
    test.release(Point::new(340.0, 240.0));
    let drawn = test.document().clone();
    let start = test.find(Part::Width);
    let at = |x: f64| Point::new(start.x + x, start.y);
    let remembers = |effects: &[Effect<Command>]| {
        let kept =
            |effect: &&Effect<Command>| matches!(effect, Effect::Command(Command::Remember(_)));
        effects.iter().filter(kept).count()
    };

    let mut effects = test.press(at(40.0));
    let mut widths = Vec::new();
    for x in [50.0, 60.0, 67.0] {
        effects.extend(test.drag(at(x)));
        widths.push(test.drawn_width());
    }
    assert!(widths.is_sorted_by(|a, b| a < b), "{widths:?}");
    assert_eq!(remembers(&effects), 0);
    let released = test.release(at(67.0));
    assert_eq!((remembers(&released), test.drawn_width()), (1, widths[2]));
    test.key(Key::KeyZ, META);
    assert_eq!(*test.document(), drawn, "one step back");
    test.key(
        Key::KeyZ,
        Modifiers {
            shift: true,
            ..META
        },
    );
    let kept = test.document().clone();

    test.0.session.annotator.escape::<()>();
    let line = Point::new(300.0, 200.0);
    test.press(line);
    test.release(line);
    test.press(at(67.0));
    test.drag(at(30.0));
    assert!(test.drawn_width() < widths[2]);
    test.key(Key::Escape, NONE);
    let released = test.release(at(30.0));
    assert_eq!((remembers(&released), test.document()), (0, &kept));
}

#[test]
fn a_dragged_opacity_is_one_step_and_is_not_offered_for_a_redaction() {
    let mut test = Test::new();
    test.click(Part::Action("edit.rectangle"));
    test.press(Point::new(300.0, 200.0));
    test.drag(Point::new(340.0, 240.0));
    test.release(Point::new(340.0, 240.0));
    let drawn = test.document().clone();
    test.click(Part::Palette);
    let start = test.find(Part::Opacity);
    let at = |x: f64| Point::new(start.x + x, start.y);
    let opacity = |test: &Test| test.document().annotations[0].style.opacity;
    let kept = |effects: &[Effect<Command>]| {
        let kept =
            |effect: &&Effect<Command>| matches!(effect, Effect::Command(Command::Remember(_)));
        effects.iter().filter(kept).count()
    };
    let mut effects = test.press(at(150.0));
    let first = opacity(&test);
    effects.extend(test.drag(at(80.0)));
    let second = opacity(&test);
    assert!(100 > first && first > second && second % 5 == 0);
    assert_eq!(kept(&effects), 0);
    assert_eq!(kept(&test.release(at(80.0))), 1);
    test.click(Part::Percentage);
    assert_eq!(opacity(&test), 100);
    test.key(Key::KeyZ, META);
    assert_eq!(opacity(&test), second);
    test.key(Key::KeyZ, META);
    assert_eq!(*test.document(), drawn);

    test.click(Part::Fill);
    test.send(Event::Menu(Some(2)));
    assert!(test.0.session.toolbar.rect_of(Part::Opacity).is_none());
}

fn output(test: &Test) -> (u32, u32) {
    let size = test.document().output_size(SIZE);
    (size.width, size.height)
}

fn typed(text: &str) -> Test {
    let mut test = Test::new();
    test.click(Part::Size);
    test.send(Event::Text(text.into()));
    test.key(Key::Enter, NONE);
    test
}

#[test]
fn a_typed_size_keeps_the_proportions_up_to_the_largest_picture() {
    for (text, size) in [
        ("200", (200, 100)),
        ("9000", (9000, 4500)),
        ("0", (400, 200)),
    ] {
        assert_eq!(output(&typed(text)), size, "{text}");
    }
    let mut test = typed("4000000000");
    assert_eq!(output(&test), (10954, 5477), "60 megapixels");
    assert!(test.0.session.annotator.is_limited(), "told");
    test.click(Part::Lock);
    test.click(Part::Field(Field::Height));
    test.send(Event::Text("4000000000".into()));
    test.key(Key::Enter, NONE);
    assert_eq!(output(&test), (10954, 5477));
    let mut test = Test::new();
    test.click(Part::Size);
    for (side, end) in [("160", Key::Tab), ("50", Key::Enter)] {
        test.send(Event::Text(side.into()));
        test.key(end, NONE);
    }
    assert_eq!(output(&test), (100, 50));
    test.key(Key::KeyZ, META);
    assert_eq!(output(&test), (400, 200), "one step");
}

#[test]
fn a_corner_shows_the_size_it_leaves_and_undo_gives_the_picture_back() {
    let mut test = Test::new();
    let before = test.document().clone();
    test.click(Part::Size);
    test.press(Point::new(600.0, 349.0));
    test.drag(Point::new(500.0, 299.0));
    assert_eq!(output(&test), (200, 100));
    test.release(Point::new(500.0, 299.0));
    let frame = test.0.session.annotator.frame();
    assert_eq!((frame.width, frame.height), (200.0, 100.0));
    let beside = Point::new(420.0, 260.0);
    test.press(beside);
    test.release(beside);
    assert_eq!(test.document().annotations.len(), 0);
    test.key(Key::KeyZ, META);
    assert_eq!(*test.document(), before);

    test.click(Part::Size);
    test.press(Point::new(600.0, 349.0));
    test.drag(Point::new(500.0, 299.0));
    test.release(Point::new(500.0, 299.0));
    test.key(Key::Escape, NONE);
    assert_eq!(*test.document(), before);
}

#[test]
fn an_open_lock_changes_one_side_until_the_sizes_close() {
    let mut test = Test::new();
    test.draw();
    let before = test.document().clone();
    test.click(Part::Size);
    test.click(Part::Lock);
    // The middle of the right side.
    test.press(Point::new(600.0, 250.0));
    test.drag(Point::new(700.0, 290.0));
    assert_eq!(output(&test), (600, 200));
    test.release(Point::new(700.0, 290.0));
    test.click(Part::Field(Field::Height));
    test.send(Event::Text("300".into()));
    test.key(Key::Enter, NONE);
    assert_eq!(output(&test), (600, 300));
    assert!(!test.0.session.annotator.free);
    test.key(Key::KeyZ, META);
    assert_eq!(*test.document(), before, "one step back");
}

#[test]
fn a_document_with_a_squeezed_or_enlarged_output_keeps_it() {
    for (width, height) in [(100, 180), (800, 400)] {
        let mut test = Test::new();
        test.0.session.annotator = Annotator::new(
            Platform::Mac,
            SIZE,
            Document {
                output_size: Some(PixelSize { width, height }),
                ..Document::default()
            },
            ToolSettings::default(),
        );
        test.click(Part::Size);
        test.key(Key::Enter, NONE);
        assert_eq!(output(&test), (width, height));
        test.click(Part::Percent(100));
        assert_eq!(output(&test), (400, 200));
    }
}

#[test]
fn escape_in_the_open_sizes_takes_back_only_the_new_size() {
    let mut test = Test::new();
    for _ in 0..3 {
        test.draw();
    }
    let drawn = test.document().clone();
    test.click(Part::Size);
    test.press(Point::new(600.0, 349.0));
    test.drag(Point::new(500.0, 299.0));
    test.release(Point::new(500.0, 299.0));
    test.key(Key::KeyZ, META);
    assert_eq!(*test.document(), drawn);
    test.key(Key::KeyZ, META);
    test.key(Key::Escape, NONE);
    assert_eq!(test.document().annotations.len(), 2);

    let mut test = Test::new();
    test.press(Point::new(300.0, 200.0));
    test.drag(Point::new(340.0, 240.0));
    test.release(Point::new(340.0, 240.0));
    test.click(Part::Size);
    test.send(Event::Focus(false));
    test.send(Event::Focus(true));
    test.key(Key::KeyD, META);
    test.key(Key::Escape, NONE);
    assert_eq!(test.document().annotations.len(), 2);
}

#[test]
fn a_size_typed_and_then_chosen_is_one_step() {
    let mut test = Test::new();
    test.click(Part::Size);
    test.send(Event::Text("300".into()));
    test.click(Part::Percent(50));
    assert_eq!(output(&test), (200, 100));
    test.key(Key::KeyZ, META);
    assert_eq!(output(&test), (400, 200));
}

#[test]
fn space_and_a_drag_move_a_zoomed_picture_and_draw_nothing() {
    let mut test = Test::new();
    let frame = |test: &Test| test.0.session.annotator.frame();
    let (plus, zero) = (Key::Equal, Key::Digit0);
    for width in [600.0, 800.0, 1200.0] {
        test.key(plus, META);
        assert_eq!(frame(&test).width, width);
    }
    let before = frame(&test);
    let (from, to) = (Point::new(300.0, 200.0), Point::new(340.0, 230.0));
    test.key(Key::Space, NONE);
    test.press(from);
    test.drag(to);
    test.release(to);
    test.send(Event::KeyUp {
        key: Key::Space,
        modifiers: NONE,
    });
    let after = frame(&test);
    assert_eq!((after.x - before.x, after.y - before.y), (40.0, 30.0));
    assert!(test.document().annotations.is_empty());
    test.press(from);
    test.drag(to);
    test.release(to);
    assert_eq!(test.document().annotations.len(), 1);
    assert_eq!(frame(&test), after, "a mark leaves the view");
    test.key(zero, META);
    assert_eq!(frame(&test).width, 400.0);

    // A grip stays under the pointer, outside the window too; then all of the picture is seen.
    test.click(Part::Size);
    test.press(Point::new(600.0, 349.0));
    test.drag(Point::new(1000.0, 549.0));
    assert_eq!(output(&test), (1200, 600));
    assert_eq!(frame(&test).right(), 1000.0);
    test.release(Point::new(1000.0, 549.0));
    assert!(frame(&test).width <= 800.0);
}

#[test]
fn a_wheel_zooms_around_the_pointer_and_fingers_move_the_picture() {
    let mut test = Test::new();
    let at = Point::new(500.0, 200.0);
    let scroll = |test: &mut Test, notches, y| {
        test.send(Event::Scroll {
            at,
            delta: Point::new(0.0, y),
            modifiers: NONE,
            notches,
        });
        test.0.session.annotator.frame()
    };
    let under = |frame: Rect| (at.x - frame.x) / frame.width;
    for _ in 0..8 {
        scroll(&mut test, Some(1.0), 16.0);
    }
    let before = test.0.session.annotator.frame();
    let closer = scroll(&mut test, Some(1.0), 16.0);
    assert!((closer.width / before.width - 1.15).abs() < 1e-9);
    assert!((under(closer) - under(before)).abs() < 0.001);
    let moved = scroll(&mut test, None, -30.0);
    assert_eq!((moved.width, moved.y), (closer.width, closer.y - 30.0));
    let back = scroll(&mut test, Some(-20.0), -320.0);
    assert_eq!(back.width, 400.0, "stops at 100 %");
}

#[test]
fn a_side_grip_changes_one_side_also_on_a_strip_and_at_the_limit() {
    let mut test = Test::new();
    test.click(Part::Size);
    test.click(Part::Lock);
    test.click(Part::Field(Field::Height));
    test.send(Event::Text("18".into()));
    test.key(Key::Enter, NONE);
    test.click(Part::Size);
    test.click(Part::Lock);
    let frame = test.0.session.annotator.frame();
    let right = Point::new(frame.right(), frame.y + frame.height / 2.0);
    test.press(right);
    test.drag(Point::new(right.x + 30.0, right.y + 20.0));
    assert_eq!(output(&test), (460, 18));
    test.drag(Point::new(right.x + 1e6, right.y));
    assert_eq!(output(&test), (16384, 18));
    assert!(test.0.session.annotator.is_limited());
}

#[test]
fn a_copied_link_waits_for_the_pointer_and_escape_leaves_the_window_open() {
    let mut test = Test::new();
    let text = RecordingCanvas::default();
    let linked = Status::Linked {
        link: Upload {
            account: "a".into(),
            server: "https://example.test".into(),
            public_id: "a".into(),
            url: "https://example.test/m/a".into(),
            output_rev: 0,
            expires_at: 0,
        },
        receipt: Some(1),
    };
    let shown = |test: &Test| test.0.title.slip.status().is_some();
    test.0.tell(linked.clone());
    test.0.event(&Event::Frame(Duration::MAX), &text);
    let row = test.0.title.slip.cover().expect("the strip").0;
    let at = Point::new(row.right() - 20.0, row.bottom() - 10.0);
    let modifiers = NONE;
    test.0.event(&Event::PointerMove { at, modifiers }, &text);
    test.pass(5);
    assert!(shown(&test));
    let left = test.0.event(&Event::PointerLeave, &text);
    assert!(
        left.iter()
            .any(|effect| matches!(effect, Effect::WakeAfter(_)))
    );
    test.pass(3);
    assert!(!shown(&test));

    // The percentage has a time of its own.
    test.0.tell(linked.clone());
    test.key(Key::Equal, META);
    test.pass(1);
    assert!(shown(&test) && test.0.zoom_until.is_none());
    test.pass(2);
    test.key(Key::Equal, META);
    test.pass(1);
    assert!(shown(&test));
    test.pass(1);
    assert!(!shown(&test));

    test.0.tell(linked);
    let escaped = test.key(Key::Escape, NONE);
    assert!(!shown(&test) && !escaped.contains(&Effect::Close));
}

#[test]
fn only_what_is_seen_of_a_strip_takes_a_click() {
    let mut test = Test::new();
    let text = RecordingCanvas::default();
    test.0.tell(Status::Failed("Upload failed"));
    test.0
        .event(&Event::Frame(Duration::from_millis(16)), &text);
    let strip = test.0.title.slip.cover().expect("the strip").0;
    let click = |test: &mut Test, y| {
        let at = Point::new(strip.right() - 20.0, y);
        test.press(at);
        stored(&test.release(at)).and_then(|(_, output)| output)
    };
    assert_eq!(click(&mut test, strip.bottom() + 1.0), None);
    test.0.tell(Status::Failed("Upload failed"));
    test.0.event(&Event::Frame(Duration::MAX), &text);
    let middle = test.0.title.slip.cover().expect("the strip").0.bottom() - 17.0;
    assert_eq!(click(&mut test, middle), Some(Output::Upload));
}

#[test]
fn a_failed_save_stays_beside_the_upload_and_escape_ends_a_typed_size_first() {
    let mut test = Test::new();
    let text = RecordingCanvas::default();
    test.0.saved(Err("Not saved"), &text);
    test.0.tell(Status::Uploading(0.2));
    test.0.tell(Status::Failed("Upload failed"));
    let failed = Some(&Status::Failed("Not saved"));
    assert_eq!(test.0.title.status(), failed);
    test.0.saved(Ok("a.png".into()), &text);
    assert!(test.0.title.slip.status().is_some());

    test.click(Part::Field(Field::Width));
    test.send(Event::Text("200".into()));
    test.key(Key::Escape, NONE);
    assert!(test.0.title.slip.status().is_some());
    assert_eq!(output(&test), (400, 200));
    let escaped = test.key(Key::Escape, NONE);
    assert!(test.0.title.slip.status().is_none() && !escaped.contains(&Effect::Close));
}

#[test]
fn marks_are_not_stored_for_a_deletion_but_again_when_it_was_canceled() {
    let mut test = Test::new();
    test.draw();
    let trash = test.0.title.trash();
    test.press(trash);
    let asked = test.release(trash);
    assert!(asked.contains(&Effect::Command(Command::Delete)));
    assert_eq!(stored(&test.send(Event::Focus(false))), None);
    test.press(trash);
    let again = test.release(trash);
    assert!(!again.contains(&Effect::Command(Command::Delete)));
    test.0.stays(None);
    assert!(test.0.deletes());
    assert_eq!(stored(&test.send(Event::Focus(false))), Some((1, None)));
}

#[test]
fn a_name_is_typed_after_a_click_and_given_away_only_once_stored() {
    let mut test = Test::new();
    let at = Point::new(409.0, 17.0);
    let hover = |test: &mut Test, at| {
        test.send(Event::PointerMove {
            at,
            modifiers: NONE,
        })
    };
    let moves = |effects: &[Effect<Command>]| effects.contains(&Effect::MoveWindow);
    let renames = |effects: &[Effect<Command>]| {
        effects.iter().find_map(|effect| match effect {
            Effect::Command(Command::Rename(label)) => Some(label.name.clone()),
            _ => None,
        })
    };
    assert!(!moves(&test.press(at)));
    assert!(moves(&hover(&mut test, Point::new(413.0, 17.0))));
    test.release(at);
    assert!(!test.0.title.is_naming(), "the window was moved");
    test.press(at);
    test.release(Point::new(300.0, 17.0));
    assert!(!test.0.title.is_naming(), "released elsewhere");

    let open = |test: &mut Test| {
        test.press(at);
        test.release(at);
        assert!(test.0.title.is_naming());
    };
    open(&mut test);
    test.send(Event::Text("lost".into()));
    let tool = test.0.session.annotator.tool();
    test.key(Key::KeyT, NONE);
    assert!(test.0.session.annotator.tool() == tool);
    let dropped = test.key(Key::Escape, NONE);
    assert_eq!(dropped, [Effect::EditText(None)], "the window stays");

    open(&mut test);
    test.send(Event::Text("Orders.PNG".into()));
    // An edit stored meanwhile comes back without the name.
    test.0.order(Document::default(), None, &mut Vec::new());
    test.0.stored(Ok(test.1.clone()));
    assert!(test.0.title.is_naming());
    let copies = test.key(Key::KeyC, META);
    let at_of = |wanted: fn(&Command) -> bool| {
        let mut effects = copies.iter();
        effects.position(|effect| matches!(effect, Effect::Command(one) if wanted(one)))
    };
    let named = at_of(|one| matches!(one, Command::Rename(label) if label.name == "Orders"));
    let stored = at_of(|one| matches!(one, Command::Store { .. }));
    assert!(named.is_some() && named < stored, "a copy has the new name");
    test.0.stored(Ok(test.1.clone()));
    let text = RecordingCanvas::default();
    let drags = |effects: &[Effect<Command>], name: &str| {
        effects.iter().any(
            |effect| matches!(effect, Effect::Command(Command::Drag(file)) if file.ends_with(name)),
        )
    };
    test.0.pull(ear::Command::Pressed, &text);
    assert!(!drags(&test.0.pull(ear::Command::Pulled, &text), "a.png"));
    let mut item = test.1.clone();
    item.meta.name = Some("Orders".into());
    assert!(drags(&test.0.renamed(Ok(item)), "Orders.png"));

    test.pass(5);
    test.0.paint(&mut RecordingCanvas::default());
    open(&mut test);
    test.send(Event::Text(String::new()));
    assert_eq!(renames(&test.send(Event::Focus(false))), Some("a".into()));
    let failed = test.0.renamed(Err("Rename failed"));
    assert!(failed.contains(&Effect::Title("Orders".into())));
    assert_eq!(
        test.0.title.status(),
        Some(&Status::Failed("Rename failed"))
    );

    hover(&mut test, at);
    test.press(at);
    let size = Size {
        width: 400.0,
        height: 300.0,
    };
    test.send(Event::View(View {
        size,
        ..View::default()
    }));
    // Hovered, and without room now.
    test.0.paint(&mut RecordingCanvas::default());
}

#[test]
fn a_name_refused_under_a_press_on_the_tab_ends_that_drag_alone() {
    let mut test = Test::new();
    let text = RecordingCanvas::default();
    let drags = |effects: &[Effect<Command>]| {
        let drag = |effect: &_| matches!(effect, Effect::Command(Command::Drag(_)));
        effects.iter().any(drag)
    };
    let at = Point::new(409.0, 17.0);
    test.press(at);
    test.release(at);
    test.send(Event::Text("Public".into()));
    let pressed = test.0.pull(ear::Command::Pressed, &text);
    let asked = pressed.iter().find_map(|effect| match effect {
        Effect::Command(Command::Rename(label)) => Some(label.clone()),
        _ => None,
    });
    asked.expect("a new name").refuse();
    test.0.renamed(Err(RENAME_FAILED));
    assert!(!drags(&test.0.pull(ear::Command::Pulled, &text)));
    test.0.pull(ear::Command::Released, &text);
    let failed = Some(&Status::Failed(RENAME_FAILED));
    assert_eq!(test.0.title.status(), failed);

    test.0.pull(ear::Command::Pressed, &text);
    assert!(drags(&test.0.pull(ear::Command::Pulled, &text)));
}
