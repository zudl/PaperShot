use std::cell::RefCell;
use std::thread;

use super::*;
use crate::canvas::recording::RecordingCanvas;

const PIXEL: PixelSize = PixelSize {
    width: 1,
    height: 1,
};
const PNG: &[u8] = b"image";

/// Every image is one pixel, its file `PNG`; what is posted runs at once.
#[derive(Clone)]
pub(crate) struct Fake;

thread_local! {
    pub(crate) static TOLD: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn pixel() -> Image {
    Image::new(PIXEL, vec![0; 4])
}

impl Shell for Fake {
    type Claim = ();
    type Movie = &'static str;

    fn decode(&self, file: &[u8]) -> io::Result<(Image, f64)> {
        if file != PNG {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((pixel(), 1.0))
    }
    fn thumbnail(_: &Path, _: PixelSize) -> Thumbnail {
        unreachable!()
    }
    fn encode(&self, _: &Image, _: f64) -> Option<Vec<u8>> {
        Some(PNG.into())
    }
    fn jpeg(_: &Image) -> Option<Vec<u8>> {
        unreachable!()
    }
    fn render(&self, _: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Option<Image> {
        paint(&mut RecordingCanvas::default());
        Some(pixel())
    }
    fn copy(&self, _: (), _: &Image, _: f64, _: Arc<Vec<u8>>, _: Change) -> Option<()> {
        Some(())
    }
    fn recover(&self, _: &Path) -> io::Result<PixelSize> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn open_recording(&self, _: Item, _: Hold) -> io::Result<Film<Self::Movie>> {
        unreachable!()
    }
    fn cut(
        recording: &Film<Self::Movie>,
        movie: &Self::Movie,
        to: &Path,
        range: Range,
        _: &Stop,
    ) -> io::Result<()> {
        assert_eq!(fs::read(&recording.item.file)?, b"movie");
        fs::write(to, format!("cut {} {}", range.start, range.end))?;
        match *movie {
            "broken" => Err(io::ErrorKind::StorageFull.into()),
            _ => Ok(()),
        }
    }
    fn local_time(&self) -> String {
        "a".into()
    }
    fn trash(path: &Path) -> io::Result<()> {
        fs::remove_dir_all(path)
    }
    fn post(&self, act: impl FnOnce() + Send + 'static) {
        act();
    }
    fn fail(&self, what: &'static str, why: String) {
        TOLD.with_borrow_mut(|told| told.push(format!("{what} {why}")));
    }
}

/// The window that asked is told only later: until then nothing else knows of the item.
#[test]
fn an_item_on_its_way_to_an_editor_does_not_expire() {
    let root = tempfile::tempdir().unwrap();
    let mut writer = Writer::open(Fake, root.path().into(), 1);
    let days = |count: u64| count * 24 * 60 * 60 * 1000 + 2;
    let add = |writer: &mut Writer<Fake>, at| {
        let history = writer.history.as_mut().unwrap();
        history.add(at, "a.png", PIXEL, PNG).unwrap();
    };
    add(&mut writer, 1);
    let opened = writer.find(None, &[]).unwrap();
    add(&mut writer, days(1));
    assert!(root.path().join("1").exists());
    drop(opened);
    add(&mut writer, days(1) + 1);
    assert!(!root.path().join("1").exists());
}

#[test]
fn a_failed_write_still_in_the_queue_is_told() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_owned();
    let (orders, queue) = mpsc::channel();
    thread::spawn(move || {
        let mut writer = Writer::open(Fake, path, 30);
        for order in queue {
            writer.run(order);
        }
    });
    let drained = || drain(&orders, Duration::from_secs(5));
    assert_eq!(drained(), Some(true));
    let lost = Edit {
        id: 1,
        original: pixel(),
        scale: 1.0,
        document: Document {
            output_size: Some(PIXEL),
            ..Document::default()
        },
        copy: None,
        copied: Default::default(),
        hand_out: false,
        stored: Box::new(|_| {}),
    };
    orders.send(Order::Edit(lost)).unwrap();
    assert_eq!(drained(), Some(false));
    assert_eq!(drained(), Some(true), "told once");
}

#[test]
fn a_trim_of_a_recording_deleted_during_its_export_is_not_a_loss() {
    let root = tempfile::tempdir().unwrap();
    let mut writer = Writer::open(Fake, root.path().into(), 30);
    let (answer, answers) = mpsc::channel();
    writer.run(Order::Trim(Trim {
        id: 1,
        range: None,
        export: Ok(None),
        hand_out: false,
        hold: Hold::default(),
        stored: Box::new(move |stored| answer.send(stored.is_err()).unwrap()),
    }));
    assert!(answers.try_recv().unwrap());
    assert!(writer.kept);
}
