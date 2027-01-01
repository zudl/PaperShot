use std::cell::{Cell, RefCell};
use std::rc::Rc;

use papershot_core::document::{RedactLook, Shape, in_points};
use papershot_core::editor::{self, Editor};
use papershot_core::event::{Button, Event, Key, Modifiers, View};
use papershot_core::geometry::{PixelRect, Point, Size};
use papershot_core::history::writer::{Capture, Edit};
use papershot_core::keymap::{Keymap, Platform};
use papershot_core::overlay::{self, Overlay};
use papershot_core::surface::{Effect, Surface};
use papershot_core::tools::ToolSettings;

use super::*;
use crate::canvas::CoreText;

type Copied = (Arc<Vec<u8>>, Vec<u8>);

/// The real one, but the clipboard is a cell and what is posted runs at once.
#[derive(Clone, Default)]
struct Here(Rc<RefCell<Option<Copied>>>);

impl Shell for Here {
    type Claim = ();
    type Recording = trim::Opened;

    fn decode(&self, file: &[u8]) -> io::Result<(Image, f64)> {
        System.decode(file)
    }
    fn thumbnail(_: &Path, _: PixelSize) -> Thumbnail {
        unreachable!()
    }
    fn encode(&self, image: &Image, scale: f64) -> Option<Vec<u8>> {
        System.encode(image, scale)
    }
    fn jpeg(_: &Image) -> Option<Vec<u8>> {
        unreachable!()
    }
    fn render(&self, size: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Option<Image> {
        System.render(size, paint)
    }
    fn copy(&self, (): (), image: &Image, scale: f64, png: Arc<Vec<u8>>, _: Change) -> Option<()> {
        self.0.replace(Some((png, tiff(image.clone(), scale)?)));
        Some(())
    }
    fn recover(&self, _: &Path) -> io::Result<PixelSize> {
        unreachable!()
    }
    fn open_recording(&self, _: Item, _: Hold) -> io::Result<trim::Opened> {
        unreachable!()
    }
    fn local_time(&self) -> String {
        local_time()
    }

    fn trash(path: &Path) -> io::Result<()> {
        std::fs::remove_dir_all(path)
    }
    fn post(&self, act: impl FnOnce() + Send + 'static) {
        act();
    }
    fn fail(&self, what: &'static str, why: String) {
        panic!("{what} {why}");
    }
}

fn answer<T: Send + 'static>(
    writer: &mut Writer<Here>,
    order: impl FnOnce(Sender<T>) -> writer::Order<Here>,
) -> T {
    let (send, answer) = mpsc::channel();
    writer.run(order(send));
    answer.try_recv().expect("an answer")
}

fn store_edit(writer: &mut Writer<Here>, edit: Edit<Here>) -> Item {
    let stored = |send: Sender<_>| -> writer::Order<Here> {
        writer::Order::Edit(Edit {
            stored: Box::new(move |stored| send.send(stored).unwrap()),
            ..edit
        })
    };
    answer(writer, stored).expect("stored").0
}

const FRAME: PixelSize = PixelSize {
    width: 320,
    height: 220,
};
const NONE: Modifiers = Modifiers {
    shift: false,
    control: false,
    alt: false,
    meta: false,
};
const META: Modifiers = Modifiers { meta: true, ..NONE };
/// Only the hidden pixels have it, BGR.
const SECRET: [u8; 3] = [255, 0, 255];

fn secret(x: u32, y: u32) -> bool {
    (91..111).contains(&x) && (51..63).contains(&y)
}

fn frame(hidden: [u8; 3]) -> Image {
    let pixels = (0..FRAME.height).flat_map(|y| {
        (0..FRAME.width).flat_map(move |x| {
            let [b, g, r] = if secret(x, y) { hidden } else { [236; 3] };
            [b, g, r, 255]
        })
    });
    Image::new(FRAME, pixels.collect())
}

fn view() -> Event {
    Event::View(View {
        size: Size {
            width: FRAME.width.into(),
            height: FRAME.height.into(),
        },
        scale: 2.0,
        dark: false,
    })
}

struct Test<S>(S);

impl<S: Surface> Test<S> {
    fn send(&mut self, event: Event) -> Vec<Effect<S::Command>> {
        self.0.event(&event, &CoreText)
    }

    fn drag(&mut self, from: (f64, f64), to: (f64, f64)) {
        let (from, at) = (Point::new(from.0, from.1), Point::new(to.0, to.1));
        let (button, modifiers) = (Button::Primary, NONE);
        self.send(Event::PointerDown {
            at: from,
            button,
            clicks: 1,
            modifiers,
        });
        self.send(Event::PointerMove { at, modifiers });
        self.send(Event::PointerUp {
            at,
            button,
            modifiers,
        });
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) -> Option<S::Command> {
        let effects = self.send(Event::KeyDown {
            key,
            repeat: false,
            modifiers,
            sign: None,
        });
        let commands = effects.into_iter().filter_map(|effect| match effect {
            Effect::Command(command) => Some(command),
            _ => None,
        });
        commands.last()
    }
}

fn keymap() -> Rc<Keymap> {
    Rc::new(Keymap::new(Platform::Mac))
}

fn decode(bytes: Vec<u8>) -> Image {
    let bitmap = NSBitmapImageRep::imageRepWithData(&NSData::from_vec(bytes)).unwrap();
    let image = bitmap.CGImage().unwrap();
    let size = PixelSize {
        width: CGImage::width(Some(&image)) as u32,
        height: CGImage::height(Some(&image)) as u32,
    };
    super::super::pixels(&image, size).unwrap()
}

/// Also mixed with its neighbours: nothing else has both more blue and more red than green.
fn shows_secret(image: &Image) -> bool {
    let pixels = image.pixels.as_chunks::<4>().0;
    let over = |channel: u8, green: u8| channel.saturating_sub(green) > 8;
    pixels
        .iter()
        .any(|[b, g, r, _]| over(*b, *g) && over(*r, *g))
}

fn assert_no_secret(here: &Here, item: &Item, size: PixelSize) {
    let (png, tiff) = here.0.take().expect("copied");
    assert_eq!(*png, std::fs::read(&item.output).unwrap(), "history output");
    for (name, bytes) in [("PNG", png.to_vec()), ("TIFF", tiff)] {
        let image = decode(bytes);
        assert_eq!(image.size, size, "{name}");
        assert!(!shows_secret(&image), "{name} contains the redacted pixels");
    }
}

#[test]
fn from_events_to_the_clipboard_without_a_redacted_pixel() {
    let root = std::env::temp_dir().join(format!("shot-annotate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let here = Here::default();
    let mut writer = Writer::open(here.clone(), root.clone(), 30);

    let mut overlay = Test(Overlay::new(
        frame(SECRET),
        Vec::new(),
        Platform::Mac,
        keymap(),
        Rc::new(Cell::new(NONE)),
        None,
        // Faint marks: not the redaction.
        Some(serde_json::from_str::<ToolSettings>(r#"{"opacity":10}"#).unwrap()),
    ));
    overlay.send(view());
    overlay.send(Event::Focus(true));
    overlay.drag((30.0, 20.0), (280.0, 180.0));
    overlay.key(Key::KeyB, NONE);
    overlay.drag((91.0, 51.0), (111.0, 63.0));
    let Some(overlay::Command::Finish {
        area, mut drawn, ..
    }) = overlay.key(Key::Enter, NONE)
    else {
        panic!("not finished");
    };
    let points = in_points(area.size(), 2.0);
    drawn.document.output_size = points;
    let capture = |writer: &mut Writer<Here>, hidden, document| {
        answer(writer, |send| {
            writer::Order::Capture(Capture {
                frame: frame(hidden),
                area,
                scale: 2.0,
                points,
                document,
                copy: Some(()),
                hand_out: false,
                stored: Box::new(move |opened, _, _| send.send(opened.item).unwrap()),
            })
        })
    };
    let mut document = drawn.document.clone();
    let mut outside = document.annotations[0].clone();
    outside.shape = Shape::Redact {
        area: PixelRect {
            x: 64,
            y: area.height as i32,
            width: 23,
            height: 16,
        },
        look: RedactLook::Solid,
    };
    document.annotations.push(outside);
    let item = capture(&mut writer, SECRET, document);
    let size = points.unwrap();
    assert_eq!(item.meta.size, size);
    assert_eq!(item.meta.document.output_size, None);
    let Shape::Redact { area, .. } = item.meta.document.annotations[0].shape else {
        panic!("no redaction");
    };
    assert_eq!(
        area,
        PixelRect {
            x: 29,
            y: 14,
            width: 13,
            height: 9
        }
    );
    assert_no_secret(&here, &item, size);
    let mut reference = Writer::open(here.clone(), root.join("reference"), 30);
    let reference = capture(&mut reference, [236; 3], drawn.document);
    let read = |file: &Path| decode(std::fs::read(file).unwrap());
    assert!(
        read(&item.output).pixels == read(&reference.output).pixels,
        "hidden pixels or the off-capture cover changed the output"
    );
    assert_eq!(item.meta.document.annotations.len(), 1);
    for file in std::fs::read_dir(item.output.parent().unwrap()).unwrap() {
        let file = file.unwrap().path();
        if file.extension().is_some_and(|ext| ext == "png") {
            assert_eq!(read(&file).size, size, "{}", file.display());
        }
    }

    let found = answer(&mut writer, |send| writer::Order::Open {
        id: None,
        open: Vec::new(),
        found: Box::new(move |found| send.send(found).unwrap()),
    });
    let writer::Found::Closed(opened) = found else {
        panic!("not opened");
    };
    assert_eq!(opened.original.size, size);
    assert_eq!(opened.scale, 1.0);
    assert!(shows_secret(&opened.original), "the test sees a secret");
    let mut window = Test(Editor::new(
        Platform::Mac,
        keymap(),
        opened.original.clone(),
        opened.scale,
        opened.item.clone(),
        ToolSettings::default(),
    ));
    window.send(view());
    let Some(editor::Command::Store {
        mut document,
        output,
        ..
    }) = window.key(Key::KeyC, META)
    else {
        panic!("not stored");
    };
    assert_eq!(output, Some(editor::Output::Copy));
    // Smaller, larger and out of proportion.
    for (width, height) in [(117, 81), (500, 320), (700, 90)] {
        let size = PixelSize { width, height };
        document.output_size = Some(size);
        let edit = Edit {
            id: opened.item.meta.created_at,
            original: opened.original.clone(),
            scale: opened.scale,
            document: document.clone(),
            copy: Some(()),
            copied: Default::default(),
            hand_out: None,
            stored: Box::new(|_| {}),
        };
        let item = store_edit(&mut writer, edit);
        assert_no_secret(&here, &item, size);
    }
    std::fs::remove_dir_all(root).unwrap();
}
