use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};

use sha2::{Digest, Sha256};

use super::*;
use crate::canvas::Canvas;
use crate::canvas::recording::{Op, RecordingCanvas};
use crate::cloud::{List as Cloud, Row};
use crate::document::{Document, Shape};
use crate::editor::trim::{Range, Timeline};
use crate::event::{Button, Event, Key, Modifiers, View};
use crate::geometry::{PixelSize, Point, Size};
use crate::history::writer::{Change, Export, Trim as TrimOrder, Writer};
use crate::history::{Meta, now};
use crate::keymap::Platform;
use crate::library::{self, Place as Where, Thumbnail};
use crate::recorder::Shell as _;
use crate::settings::{Format, Recording, window};
use crate::surface::Effect;
use crate::upload::account::Device;
use crate::upload::ways::Known;
use crate::upload::{self, Failure, Live, Notice, Target, Upload};

const FRAME: PixelSize = PixelSize {
    width: 40,
    height: 30,
};

/// An image is only its size; so is its file.
#[derive(Clone)]
struct System;

impl flow::Shell for System {
    const PLATFORM: Platform = Platform::Mac;

    fn computer() -> Option<String> {
        None
    }
    fn load(&self, _: &str) -> Result<Option<Device>, &'static str> {
        Ok(Some(device()))
    }
    fn store(&self, _: &str, _: &Device) -> Result<(), &'static str> {
        Ok(())
    }
    fn delete(&self, _: &str) -> Result<(), &'static str> {
        Ok(())
    }
    fn open_browser(&self, _: &str) -> bool {
        true
    }
}

fn device() -> Device {
    Device {
        token: "token".into(),
        account_id: "test@example.test".into(),
        email: "shown@example.test".into(),
    }
}

impl writer::Shell for System {
    type Claim = isize;
    type Recording = Item;

    fn decode(&self, file: &[u8]) -> io::Result<(Image, f64)> {
        let [width, height] = [file[0], file[1]].map(u32::from);
        Ok((blank(PixelSize { width, height }), 1.0))
    }
    fn thumbnail(_: &Path, _: PixelSize) -> Thumbnail {
        Thumbnail::default()
    }
    fn encode(&self, image: &Image, _: f64) -> Option<Vec<u8>> {
        Some(vec![image.size.width as u8, image.size.height as u8])
    }
    fn jpeg(_: &Image) -> Option<Vec<u8>> {
        unreachable!()
    }
    fn render(&self, size: PixelSize, paint: impl FnOnce(&mut dyn Canvas)) -> Option<Image> {
        paint(&mut RecordingCanvas::default());
        Some(blank(size))
    }
    fn copy(&self, at: isize, _: &Image, _: f64, png: Arc<Vec<u8>>, change: Change) -> Option<()> {
        if let Some(after) = put(at, Board::Image(png.to_vec())) {
            change.set(after).unwrap();
        }
        Some(())
    }
    fn recover(&self, _: &Path) -> io::Result<PixelSize> {
        unreachable!()
    }
    fn open_recording(&self, item: Item, _: Hold) -> io::Result<Item> {
        Ok(item)
    }
    fn local_time(&self) -> String {
        "a".into()
    }
    fn trash(path: &Path) -> io::Result<()> {
        if REFUSES_TRASH.get() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        TRASHED.set(TRASHED.get() + 1);
        fs::remove_dir_all(path)
    }
    fn post(&self, act: impl FnOnce() + Send + 'static) {
        act();
    }
    fn fail(&self, what: &'static str, _: String) {
        TOLD.with_borrow_mut(|told| told.push(what));
    }
}

impl recorder::Shell for System {
    type Running = ();

    fn with_flow(act: impl FnOnce(&mut recorder::Flow<Self>)) {
        System::with(|captures| act(&mut captures.recording.borrow_mut()));
    }
    fn claim_later(&self) -> isize {
        self.change()
    }
    fn end(&self, (): &(), _: bool) {}
    fn count(&self, (): &()) {}
    fn show(&self, (): &(), _: Duration) {}
    fn status(&self, _: &str) {}
    fn hold(&self, _: &Self::Running, _: bool) {}
    fn beep(&self) {}
}

fn blank(size: PixelSize) -> Image {
    Image::new(size, vec![0; (size.width * size.height * 4) as usize])
}

#[derive(Clone, Debug, PartialEq)]
enum Board {
    Empty,
    Image(Vec<u8>),
    File(PathBuf),
    Text(String),
}

type OnLibrary = Box<dyn Fn(LibraryCommand)>;
type OnEdit = Box<dyn Fn(&Host<Editor>, EditorCommand)>;

thread_local! {
    static CAPTURES: RefCell<Option<Rc<Captures<System>>>> = RefCell::default();
    static IN_POINTS: Cell<bool> = const { Cell::new(false) };
    static BOARD: RefCell<(isize, Board)> = const { RefCell::new((1, Board::Empty)) };
    static TOLD: RefCell<Vec<&'static str>> = RefCell::default();
    static ASKED: RefCell<Vec<String>> = RefCell::default();
    static ANSWER: Cell<bool> = const { Cell::new(true) };
    /// The third button, where there is one.
    static MORE: Cell<bool> = const { Cell::new(false) };
    static SERVER: RefCell<Option<Server>> = RefCell::default();
    static CHECKED: RefCell<Option<Result<(), String>>> = RefCell::default();
    static TRASHED: Cell<u8> = const { Cell::new(0) };
    static ID: Cell<u64> = const { Cell::new(0) };
    /// While a question is open.
    static REFUSES_TRASH: Cell<bool> = const { Cell::new(false) };
    static MEANWHILE: Cell<Option<fn()>> = const { Cell::new(None) };
    static PENDING: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::default();
    static LIBRARY: RefCell<Option<OnLibrary>> = RefCell::default();
    static SETUP: Cell<usize> = const { Cell::new(0) };
    static ACCOUNT: RefCell<Option<Account>> = RefCell::default();
    static EDIT: RefCell<BTreeMap<u64, OnEdit>> = RefCell::default();
    static ITEM: Cell<Option<Item>> = const { Cell::new(None) };
    static REVEALED: RefCell<Vec<PathBuf>> = RefCell::default();
    static ENTRIES: Cell<usize> = const { Cell::new(0) };
    static TODAY: RefCell<String> = RefCell::default();
    /// The answer to the dialog; without one it is canceled.
    static SAVE_TO: RefCell<Option<PathBuf>> = RefCell::default();
    static DIALOGS: Cell<usize> = const { Cell::new(0) };
    static REFUSES: Cell<bool> = const { Cell::new(false) };
}

/// `None`: something newer is there.
fn put(at: isize, content: Board) -> Option<isize> {
    BOARD.with_borrow_mut(|board| {
        (board.0 == at).then(|| {
            *board = (at + 1, content);
            board.0
        })
    })
}

fn paste() -> Board {
    BOARD.with_borrow(|board| board.1.clone())
}

fn text(text: &str) -> Board {
    Board::Text(text.into())
}

/// With whether it is closed, and what follows.
struct Host<S>(Rc<RefCell<S>>, Rc<Cell<bool>>, Rc<dyn Fn()>);

impl<S> Host<S> {
    fn new(surface: S) -> Self {
        Self::closing(surface, || {})
    }

    fn closing(surface: S, closed: impl Fn() + 'static) -> Self {
        Self(
            Rc::new(RefCell::new(surface)),
            Rc::default(),
            Rc::new(closed),
        )
    }
}

impl<S> Clone for Host<S> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), self.1.clone(), self.2.clone())
    }
}

impl<S: Surface + 'static> Window<S> for Host<S> {
    fn update(&self, change: impl FnOnce(&mut S) -> Vec<Effect<S::Command>>) {
        change(&mut self.0.borrow_mut());
    }
    fn show(&self) {}
    fn bring_back(&self) {}
    fn hide(&self) {}
    fn leave(&self) {}
    fn close(&self) {
        if !self.1.replace(true) {
            (self.2)();
        }
    }
    fn is_open(&self) -> bool {
        !self.1.get()
    }
}

impl Shell for System {
    type Host<T: Surface + 'static> = Host<T>;
    type Display = u8;

    fn with(act: impl FnOnce(&Captures<Self>)) {
        let captures = CAPTURES.with_borrow(Clone::clone);
        // The thread of a connection has none.
        if let Some(captures) = captures {
            act(&captures);
        }
    }
    fn text(&self) -> Option<Rc<dyn TextMeasure>> {
        Some(Rc::new(RecordingCanvas::default()))
    }
    fn display(&self) -> Option<u8> {
        Some(7)
    }
    fn open_editor(
        &self,
        _: Option<u8>,
        opened: Opened,
        command: impl Fn(&Host<Editor>, EditorCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Editor>> {
        let id = opened.item.meta.created_at;
        EDIT.with_borrow_mut(|edit| edit.insert(id, Box::new(command)));
        let platform = Platform::Mac;
        let keys = Rc::new(Keymap::new(platform));
        let tools = Default::default();
        let editor = Editor::new(platform, keys, opened.original, 1.0, opened.item, tools);
        Some(Host::closing(editor, closed))
    }
    fn open_trim(
        &self,
        _: Option<u8>,
        item: Item,
        _: impl Fn(&Host<Trim>, trim::Command) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Trim>> {
        let timeline = Timeline::new(vec![0, 1, 2]).unwrap();
        let keys = Rc::new(Keymap::new(Platform::Mac));
        let trim = Trim::new(Platform::Mac, keys, timeline, item);
        Some(Host::closing(trim, closed))
    }
    fn change(&self) -> isize {
        BOARD.with_borrow(|board| board.0)
    }
    fn claim(&self) -> Option<isize> {
        put(self.change(), Board::Empty)
    }
    fn claimed(&self, at: &isize) -> Option<isize> {
        Some(*at)
    }
    fn claim_at(&self, at: isize) -> isize {
        at
    }
    fn copy_file(&self, at: isize, file: PathBuf) -> Result<Option<isize>, String> {
        Ok(put(at, Board::File(file)))
    }
    fn replace(&self, at: isize, clip: Clip) -> Result<Option<isize>, String> {
        if REFUSES.get() {
            return Err("refused".into());
        }
        let content = match clip {
            Clip::Files(files) => Board::File(files[0].clone()),
            Clip::Text(text) => Board::Text(text),
        };
        Ok(put(at, content))
    }
    fn clear(&self, at: isize) -> Option<isize> {
        put(at, Board::Empty)
    }

    fn reveal(&self, files: Vec<PathBuf>) {
        REVEALED.replace(files);
    }
    fn show_general(&self) {}
    fn ask_where(&self, _: Option<&Place<Self>>, wanted: &Wanted) -> Option<PathBuf> {
        DIALOGS.set(DIALOGS.get() + 1);
        if let Some(act) = MEANWHILE.take() {
            act();
        }
        let answer = SAVE_TO.with_borrow(Clone::clone)?;
        Some(match wanted {
            Wanted::File(file) if answer.is_dir() => answer.join(file.file_name().unwrap()),
            _ => answer,
        })
    }
    fn cancel(&self) {}
    fn nothing(&self, _: &str) {}
    fn remember(&self, _: [ToolSettings; 2]) {}
    fn present(&self, dialog: impl FnOnce(&Captures<Self>) + Send + 'static) {
        System::with(dialog);
    }
    fn choose(&self, question: &Question) -> Answer {
        let asked = format!("{} {}", question.title, question.details);
        ASKED.with_borrow_mut(|all| all.push(asked));
        if let Some(act) = MEANWHILE.take() {
            act();
        }
        match question.more {
            Some(_) if MORE.get() => Answer::More,
            _ if ANSWER.get() => Answer::Act,
            _ => Answer::Leave,
        }
    }
    fn account(&self, account: Account, _: String) {
        ACCOUNT.replace(Some(account));
    }
    fn show_account(&self) {}
    fn show_server(&self) {
        SETUP.set(SETUP.get() + 1);
    }
    fn expiry_days(&self) -> Option<u16> {
        Some(7)
    }
    fn in_points(&self) -> bool {
        IN_POINTS.get()
    }
    fn set_server(&self, server: Option<Server>) -> Result<(), String> {
        SERVER.replace(server);
        Ok(())
    }
    fn server_checked(&self, result: Option<Result<(), String>>) {
        CHECKED.replace(result);
    }
    fn open_library(
        &self,
        command: impl Fn(LibraryCommand) + 'static,
        _: impl Fn() + 'static,
    ) -> Option<Host<Library>> {
        LIBRARY.replace(Some(Box::new(command)));
        let keys = Rc::new(Keymap::new(Platform::Mac));
        Some(Host::new(Library::new(Platform::Mac, keys)))
    }
    fn entries(history: &History, list: &List) -> Vec<Entry> {
        ENTRIES.set(history.items().len());
        let day = |_| (String::new(), String::new());
        library::entries(history, list, now(), day, |_| String::new())
    }
    fn day(_: u64) -> String {
        TODAY.with_borrow(Clone::clone)
    }
}

struct Test {
    captures: Rc<Captures<System>>,
    orders: Receiver<Order<System>>,
    writer: Writer<System>,
    uploads: Receiver<upload::Order>,
    root: tempfile::TempDir,
}

impl Test {
    fn new() -> Self {
        Self::on(Some(SERVER_A))
    }

    fn on(address: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let (sender, orders) = channel();
        let (upload, uploads) = channel();
        let heard = |event| System::with(|captures| captures.heard(event));
        let flow = Flow::with_orders(
            System,
            address.map(Into::into),
            // Of the tests, the key of a server is its address.
            Arc::new(Ways::from(Known {
                main: address.unwrap_or_default().into(),
                key: address.unwrap_or_default().into(),
                ..Known::default()
            })),
            Some(upload),
            heard,
        );
        let captures = Rc::new(Captures::with_uploads(System, sender, flow));
        CAPTURES.replace(Some(captures.clone()));
        Self {
            captures,
            orders,
            writer: Writer::open(System, root.path().into(), 30),
            uploads,
            root,
        }
    }

    fn write(&mut self) {
        while let Ok(order) = self.orders.try_recv() {
            self.writer.run(order);
        }
        assert!(self.captures.exports.wait(QUIT_TIMEOUT));
    }

    fn keep(&mut self, area: PixelRect, output: Output) {
        let drawn = Drawn::default();
        self.captures
            .keep(7, blank(FRAME), 1.0, area, drawn, output);
        self.write();
    }

    fn capture(&mut self) -> u64 {
        self.keep(whole(FRAME), Output::Copy);
        self.touch();
        self.shown().item
    }

    fn edit(&mut self, width: u32, output: Option<Output>) {
        self.order(width, output);
        self.write();
    }

    /// An edit that makes the output `width` wide, not written yet.
    fn order(&self, width: u32, output: Option<Output>) {
        let document = Document {
            output_size: Some(PixelSize { width, height: 1 }),
            ..Document::default()
        };
        let (id, host) = self.captures.editors.0.borrow()[0].clone();
        host.update(|editor| {
            editor.event(&Event::Perform("edit.upload"), &RecordingCanvas::default())
        });
        EDIT.with_borrow(|edit| {
            edit[&id](
                &host,
                EditorCommand::Store {
                    document,
                    output,
                    label: Label::new("a".into()),
                },
            );
        });
    }
}

impl Test {
    fn uploads(&mut self) -> Vec<Target> {
        self.write();
        let orders = self.uploads.try_iter();
        orders
            .filter_map(|order| match order {
                upload::Order::Upload(request) => Some(request.target),
                _ => None,
            })
            .collect()
    }

    fn upload(&mut self) -> Target {
        self.keep(whole(FRAME), Output::Upload);
        let [target] = &self.uploads()[..] else {
            panic!("one upload");
        };
        target.clone()
    }

    fn live(&self) -> Live {
        self.captures.uploads.borrow().live().unwrap_or_default()
    }

    fn window(&self) -> (Revision, Host<Editor>) {
        let id = self.captures.untouched.get().expect("a window");
        let editor = self.captures.editors.get(id).unwrap();
        let revision = editor.0.borrow().revision();
        (revision, editor)
    }

    fn touch(&self) {
        let key = Event::KeyDown {
            key: Key::KeyR,
            repeat: false,
            modifiers: Default::default(),
            sign: None,
        };
        let text = RecordingCanvas::default();
        self.window().1.update(|editor| editor.event(&key, &text));
    }

    fn recording(&self) -> Host<Trim> {
        let id = self.captures.untouched.get().expect("a window");
        self.captures.trimmers.get(id).unwrap()
    }

    fn shown(&self) -> Revision {
        self.window().0
    }

    fn says(&self, text: &str) -> bool {
        said(&self.window().1, text)
    }

    /// Runs until it is stopped, and is not in the history before `Job::run`.
    fn record(&self) -> recorder::Job<System> {
        let (history, orders) = (self.root.path().into(), self.captures.writer.clone());
        let stored = Box::new(|item, file, shown| {
            System::with(|captures| captures.recorded(item, file, shown));
        });
        let (job, link) = recorder::Job::new(System, history, orders, Format::Mp4, stored);
        let settings = Recording::default();
        System::with_flow(|flow| flow.begin((), link, &settings));
        job
    }

    fn finish(&mut self, job: recorder::Job<System>) {
        job.run(|file, _| {
            fs::write(file, "movie").unwrap();
            Ok(Some(recorder::Taken {
                finished: Some(FRAME),
                why: None,
            }))
        });
        self.write();
    }

    fn library(&mut self, command: LibraryCommand) {
        LIBRARY.with_borrow(|library| library.as_ref().unwrap()(command));
        self.write();
    }
}

#[test]
fn retina_capture_keeps_only_points_unless_the_chosen_output_is_larger() {
    let points = PixelSize {
        width: 20,
        height: 15,
    };
    let smaller = PixelSize {
        width: 10,
        height: 12,
    };
    let larger = PixelSize {
        width: 21,
        height: 12,
    };
    for (on, scale, chosen, stored, output_size) in [
        (true, 2.0, None, points, None),
        (true, 2.0, Some(points), points, None),
        (true, 2.0, Some(smaller), points, Some(smaller)),
        (true, 2.0, Some(larger), FRAME, Some(larger)),
        (false, 2.0, None, FRAME, None),
        (true, 1.0, None, FRAME, None),
    ] {
        let mut test = Test::new();
        let drawn = Drawn {
            document: Document {
                output_size: chosen,
                ..Document::default()
            },
            sized: chosen.is_some(),
            ..Drawn::default()
        };
        IN_POINTS.set(on);
        test.captures
            .keep(7, blank(FRAME), scale, whole(FRAME), drawn, Output::Copy);
        IN_POINTS.set(false);
        test.write();
        let item = &test.writer.history().unwrap().items()[0];
        let expected = Document {
            output_size,
            ..Document::default()
        };
        assert_eq!(item.meta.size, stored);
        assert_eq!(item.meta.document, expected);
        let out = expected.output_size(stored);
        assert_eq!(
            paste(),
            Board::Image(vec![out.width as u8, out.height as u8])
        );
        let mut files = fs::read_dir(item.directory().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        files.sort();
        if output_size.is_some() {
            assert_eq!(files, ["a.png", "meta.json", "original.png"]);
            assert_eq!(
                fs::read(item.source()).unwrap(),
                [stored.width as u8, stored.height as u8]
            );
        } else {
            assert_eq!(files, ["a.png", "meta.json"]);
        }
    }
}

fn said<S: Surface + 'static>(window: &Host<S>, text: &str) -> bool {
    let mut canvas = RecordingCanvas::default();
    window.update(|surface| surface.event(&Event::Frame(Duration::MAX), &canvas));
    window.0.borrow_mut().paint(&mut canvas);
    let said = |op: &Op| matches!(op, Op::Text(said, ..) if said == text);
    canvas.0.iter().any(said)
}

const URL: &str = "https://example.test/m/capture";

const SERVER_A: &str = "https://example.test";

fn link(target: &Target) -> Upload {
    Upload {
        account: target.account.clone(),
        server: SERVER_A.into(),
        public_id: "capture".into(),
        url: URL.into(),
        output_rev: target.output_rev,
        expires_at: now() + 1_000_000,
    }
}

fn published(target: Target) {
    let link = link(&target);
    kept(&target, &link);
    notice(Notice::LinkReady(target, link));
}

/// In the history, as the thread of the uploads does it before it tells of the link.
fn kept(target: &Target, link: &Upload) {
    let (output, upload) = (target.output.clone(), link.clone());
    let save = Order::SaveUpload(upload::Save { output, upload }, channel().0);
    System::with(|captures| captures.send(save));
}

fn notice(notice: Notice) {
    System::with(|captures| captures.heard(flow::Event::Notice(notice)));
}

fn picture(width: u8) -> Board {
    Board::Image(vec![width, 1])
}

fn foreign() {
    put(System.change(), text("foreign")).unwrap();
}

#[test]
fn only_a_copy_puts_edits_on_the_clipboard() {
    let mut test = Test::new();
    let id = test.capture();
    let taken = (System.change(), paste());
    // As on closing, and as with an output that is no copy.
    test.edit(2, None);
    test.edit(3, Some(Output::Save));
    assert_eq!((System.change(), paste()), taken);

    test.edit(4, Some(Output::Copy));
    assert_eq!(paste(), picture(4));
    test.edit(5, None);
    assert_eq!(paste(), picture(4));
    test.order(6, Some(Output::Copy));
    foreign();
    test.write();
    assert_eq!(paste(), text("foreign"));

    // The link of an upload the user asked for still finds its clipboard.
    test.order(7, Some(Output::Upload));
    // This Editor does not draw the edit: its draft would hide the item.
    test.captures.editors.forget(id);
    test.write();
    let [target] = &test.uploads()[..] else {
        panic!("one upload");
    };
    published(target.clone());
    assert_eq!(paste(), text(URL));

    let job = test.record();
    test.finish(job);
    let taken = (System.change(), paste());
    let id = test.recording().0.borrow().revision().item;
    let store = trim::Store {
        range: Some(Range { start: 1, end: 2 }),
        changed: true,
        output: None,
        label: Label::default(),
        press: trim::Press::default(),
        stop: trim::Stop::default(),
    };
    test.captures.trim(id, &store.clone(), |stored| {
        let export = test.root.path().join("export");
        fs::write(&export, "cut").unwrap();
        test.captures.send(Order::Trim(TrimOrder {
            id,
            range: store.range,
            export: Ok(Some(Export(export))),
            hand_out: None,
            hold: Hold::default(),
            stored,
        }));
    });
    test.write();
    assert_eq!((System.change(), paste()), taken);
}

#[test]
fn the_window_of_a_recording_that_ends_under_save_as_opens_after_it() {
    let mut test = Test::new();
    test.capture();
    let job = test.record();
    test.finish(job);
    let id = test.recording().0.borrow().revision().item;
    test.captures.trimmers.get(id).unwrap().close();
    let mut items = test.writer.history().unwrap().items().iter();
    let film = items
        .find(|item| item.meta.created_at == id)
        .unwrap()
        .clone();
    let open = |captures: &Captures<System>| captures.trimmers.items().len();
    PENDING.replace(Some(Box::new(move || {
        System::with(|captures| {
            captures.recorded(film.clone(), None, Some((film.clone(), None)));
            assert_eq!(open(captures), 0);
        });
    })));
    MEANWHILE.set(Some(|| PENDING.take().unwrap()()));
    test.edit(6, Some(Output::Save));
    assert_eq!((DIALOGS.take(), open(&test.captures)), (1, 1));
}

#[test]
fn a_failed_save_is_told_in_its_window_or_by_the_app_without_one() {
    let mut test = Test::new();
    test.capture();
    let (revision, window) = test.window();
    test.captures.saved(revision, Err("Copy not saved"));
    assert!(test.says("Copy not saved"));
    assert!(TOLD.take().is_empty());

    window.close();
    test.captures.saved(revision, Err("Copy not saved"));
    assert_eq!(TOLD.take(), ["Copy not saved"]);
}

fn files(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let entries = fs::read_dir(folder).unwrap().filter_map(|entry| {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        // Of macOS, on exFAT.
        let ours = !name.starts_with("._");
        ours.then(|| (name, fs::read(entry.path()).unwrap()))
    });
    entries.collect()
}

#[test]
fn save_as_writes_the_revision_of_the_press_where_the_person_says_and_nothing_when_canceled() {
    let folder = tempfile::tempdir().unwrap();
    let contents = || files(folder.path());
    let mut test = Test::new();
    let id = test.capture();
    // Canceled.
    test.edit(3, Some(Output::Save));
    assert_eq!((DIALOGS.take(), contents().len()), (1, 0));
    assert!(TOLD.take().is_empty() && test.captures.may_quit());

    // Another edit is stored, one more is saved and the person quits while the dialog is open.
    let theirs = folder.path().join("theirs.png");
    fs::write(&theirs, "theirs").unwrap();
    SAVE_TO.replace(Some(theirs.clone()));
    test.order(4, Some(Output::Save));
    assert!(!test.captures.may_quit(), "nothing has asked where yet");
    assert_eq!(TOLD.take().len(), 1);
    test.write();
    assert_eq!(
        (DIALOGS.take(), fs::read(&theirs).unwrap()),
        (1, vec![4, 1])
    );

    let item = test.writer.history().unwrap().items()[0].clone();
    let press = vec![(
        Revision::from(&item),
        item.snapshot().unwrap(),
        Hold::default(),
    )];
    test.edit(5, None);
    MEANWHILE.replace(Some(|| {
        System::with(|captures| {
            assert!(captures.may_quit());
            assert_eq!(captures.busy(false, false), Some(Busy::Saving));
            captures.save(Vec::new(), Asker::Library);
            assert_eq!(DIALOGS.get(), 1, "the next one waits");
        });
    }));
    fs::write(&theirs, "theirs").unwrap();
    test.captures.save(press, Asker::Capture);
    test.write();
    assert_eq!(DIALOGS.take(), 2);
    assert_eq!(fs::read(&theirs).unwrap(), [4, 1], "the dialog has asked");
    assert_eq!(contents().len(), 1);

    // Without its extension it has another name, and that one was not asked about.
    fs::write(folder.path().join("b.png"), "theirs").unwrap();
    SAVE_TO.replace(Some(folder.path().join("b")));
    test.edit(6, Some(Output::Save));
    assert_eq!(contents()["b.png"], b"theirs");
    // As one that comes after the answer.
    let late = saved::Target::file(folder.path().join("c.png"), Path::new("a.png"));
    fs::write(folder.path().join("c.png"), "theirs").unwrap();
    let item = test.writer.history().unwrap().items()[0].clone();
    let refused = saved::save(&item.snapshot().unwrap(), 9, &late).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(contents()["c.png"], b"theirs");
    SAVE_TO.replace(Some(folder.path().join("d.png")));
    test.edit(6, Some(Output::Save));
    assert_eq!(contents()["d.png"], [6, 1]);

    test.captures.open_library();
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert!(
        test.has(id),
        "the answers of the thread that writes do not arrive here"
    );
    test.captures.exporting.take();
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert!(!test.has(id));
    assert_eq!(contents().len(), 4, "and nothing half done");
}

#[test]
fn several_are_saved_with_one_question_and_never_over_a_file() {
    let folder = tempfile::tempdir().unwrap();
    SAVE_TO.replace(Some(folder.path().into()));
    fs::write(folder.path().join("a.png"), "theirs").unwrap();
    let mut test = Test::new();
    test.capture();
    test.edit(2, None);
    let edited = test.shown();
    // This Editor does not draw the edit: its draft would hide the item.
    test.captures.editors.forget(edited.item);
    test.capture();
    let revisions = vec![edited, test.shown()];
    test.captures.open_library();
    test.library(LibraryCommand::Save(revisions));
    test.write();
    assert_eq!((DIALOGS.take(), TOLD.take()), (1, vec![]));
    let saved = files(folder.path());
    assert_eq!(saved["a.png"], b"theirs");
    assert_eq!(saved["a 2.png"], [2, 1]);
    assert_eq!(saved["a 3.png"], [40, 30]);
}

#[test]
fn a_saved_file_is_shown_only_while_it_is_of_the_present_version() {
    let folder = tempfile::tempdir().unwrap();
    SAVE_TO.replace(Some(folder.path().into()));
    let mut test = Test::new();
    test.capture();
    let mut shown = |width, output| {
        test.edit(width, output);
        let item = test.writer.history().unwrap().items()[0].clone();
        saved::current(&item)
    };
    assert_eq!(shown(2, None), None);
    let file = shown(3, Some(Output::Save)).unwrap();
    assert_eq!(fs::read(&file).unwrap(), [3, 1]);
    fs::write(&file, [9, 9]).unwrap();
    assert_eq!(shown(3, None), None, "changed by the person");
    assert_eq!(shown(4, None), None);
}

#[test]
fn quitting_waits_for_the_writer_and_stops_after_a_loss() {
    let Test {
        captures,
        orders,
        mut writer,
        root: _root,
        ..
    } = Test::new();
    let drawn = Drawn::default();
    captures.keep(7, blank(FRAME), 1.0, whole(FRAME), drawn, Output::Copy);
    assert!(!captures.saved_all(Duration::ZERO));
    assert_eq!(
        TOLD.take(),
        [concat!(env!("APP_NAME"), " is still saving.")]
    );

    std::thread::spawn(move || {
        for order in orders {
            writer.run(order);
        }
    });
    let (finish, finished) = channel::<()>();
    captures.exports.run(move || finished.recv().unwrap());
    assert!(!captures.saved_all(Duration::from_millis(100)));
    assert_eq!(
        TOLD.take(),
        [concat!(env!("APP_NAME"), " is still saving.")]
    );
    finish.send(()).unwrap();
    assert!(captures.saved_all(QUIT_TIMEOUT));
    assert!(TOLD.take().is_empty());
    captures.send(Order::Edit(Edit {
        id: 1,
        original: blank(FRAME),
        scale: 1.0,
        document: Document::default(),
        copy: None,
        copied: Default::default(),
        hand_out: None,
        stored: Box::new(|_| {}),
    }));
    assert!(!captures.saved_all(QUIT_TIMEOUT));
    assert_eq!(TOLD.take(), [concat!(env!("APP_NAME"), " did not quit.")]);
}

#[test]
fn a_link_replaces_only_its_capture_else_it_is_offered() {
    let mut test = Test::new();
    let target = test.upload();
    published(target);
    assert_eq!(paste(), text(URL));
    assert!(test.says("Copied"));

    let target = test.upload();
    foreign();
    published(target);
    assert_eq!(paste(), text("foreign"));
    assert!(test.says("Copy") && !test.says("Copied"));
    // The window of the test has no width.
    assert!(test.says("…/m/capture"));
}

#[test]
fn copying_the_offered_link_never_uploads() {
    let mut test = Test::new();
    let target = test.upload();
    foreign();
    published(target.clone());
    let (revision, host) = test.window();
    let mut copy = || {
        let asked = EditorCommand::CopyLink(revision, link(&target));
        EDIT.with_borrow(|edit| edit[&revision.item](&host, asked));
        assert!(test.uploads().is_empty());
    };
    copy();
    assert_eq!(paste(), text(URL));
    assert!(said(&host, "Copied"));

    foreign();
    System::with(|captures| assert!(captures.account(&window::Command::Disconnect)));
    copy();
    assert_eq!(paste(), text("foreign"));
    assert!(said(&host, "Server or account changed"));
}

/// The offer stays open as long as the user likes, and the Editor works beside it.
#[test]
fn an_offered_link_is_not_given_out_after_its_capture_was_edited() {
    let mut test = Test::new();
    let target = test.upload();
    let id = test.shown().item;
    foreign();
    test.window().1.close();
    ID.set(id);
    MEANWHILE.set(Some(|| {
        System::with(|captures| {
            captures.send(Order::Edit(Edit {
                id: ID.get(),
                original: blank(FRAME),
                scale: 1.0,
                document: Document {
                    output_size: Some(PixelSize {
                        width: 2,
                        height: 1,
                    }),
                    ..Document::default()
                },
                copy: None,
                copied: Default::default(),
                hand_out: None,
                stored: Box::new(|_| {}),
            }));
        });
    }));
    published(target);
    test.write();
    let asked = ASKED.take();
    assert_eq!(asked.len(), 2);
    assert!(asked[1].starts_with(crate::upload::flow::CHANGED));
    assert_eq!(paste(), text("foreign"));
}

#[test]
fn an_edit_ends_the_upload_of_the_older_revision() {
    let mut test = Test::new();
    let target = test.upload();
    let id = test.shown().item;
    test.captures.open_editor(Some(id));
    test.write();
    let host = test.captures.editors.get(id).unwrap();
    EDIT.with_borrow(|edit| edit[&id](&host, EditorCommand::Edited));
    test.captures.upload(
        Revision {
            item: id,
            output: 0,
        },
        None,
        false,
        None,
        None,
    );
    assert!(test.uploads().is_empty());
    assert_eq!(TOLD.take(), ["The previous upload is still stopping."]);
    let before = paste();
    // The service was faster than the cancellation.
    published(target);
    assert_eq!(paste(), before);
    assert!(ASKED.take().is_empty());
    let told = "The upload finished before it could be canceled.";
    assert_eq!(TOLD.take(), [told]);

    test.edit(2, None);
    test.captures.editors.forget(id);
    test.captures.upload(
        Revision {
            item: id,
            output: 0,
        },
        None,
        false,
        None,
        None,
    );
    assert!(test.uploads().is_empty());
    assert!(ASKED.take()[0].starts_with(crate::upload::flow::CHANGED));
}

#[test]
fn an_edit_and_a_disconnect_do_not_hide_that_the_older_revision_may_be_online() {
    let mut test = Test::new();
    let target = test.upload();
    let (revision, host) = test.window();
    EDIT.with_borrow(|edit| edit[&revision.item](&host, EditorCommand::Edited));
    test.captures.account(&window::Command::Disconnect);
    let link = link(&target);
    notice(Notice::Failed(target, Failure::MayBeOnline(link)));
    assert!(ASKED.take()[0].starts_with("The link may still work."));
}

#[test]
fn a_draft_that_did_not_end_the_upload_gets_no_link() {
    let mut test = Test::new();
    let target = test.upload();
    let window = test.window().1;
    let draft = Document {
        output_size: Some(PixelSize {
            width: 2,
            height: 1,
        }),
        ..Document::default()
    };
    test.captures.look_up(
        |history| Ok(history.items()[0].clone()),
        |_, found| ITEM.set(found.ok()),
    );
    test.write();
    let mut item = ITEM.take().unwrap();
    let id = item.meta.created_at;
    item.meta.document = draft;
    let keys = Rc::new(Keymap::new(Platform::Mac));
    let editor = Editor::new(
        Platform::Mac,
        keys,
        blank(FRAME),
        1.0,
        item,
        Default::default(),
    );
    test.captures.editors.forget(id);
    test.captures.editors.add(id, Host::new(editor));
    let before = paste();
    published(target);
    assert_eq!(paste(), before);
    assert!(said(&window, "Capture changed. Upload it again."));
}

#[test]
fn a_refused_sign_in_uploads_again_only_when_asked_and_connected() {
    let mut test = Test::new();
    let target = test.upload();
    notice(Notice::Failed(target, Failure::SignInRequired));
    assert!(test.says("Access expired or revoked"));
    assert!(matches!(ACCOUNT.take(), Some(Account::Disconnected)));
    assert!(test.uploads().is_empty() && test.captures.may_quit());

    let revision = test.shown();
    let again = |test: &mut Test| {
        let change = Some(System.change());
        test.captures.upload(revision, change, false, None, None);
        assert!(test.uploads().is_empty());
        assert!(matches!(ACCOUNT.take(), Some(Account::Connecting)));
    };
    again(&mut test);
    assert!(test.captures.account(&window::Command::CancelConnect));
    assert!(test.says("Not uploaded"));

    again(&mut test);
    test.captures
        .heard(flow::Event::Connected(2, Ok((device(), SERVER_A.into()))));
    let [target] = &test.uploads()[..] else {
        panic!("one upload");
    };
    published(target.clone());
    assert_eq!(paste(), text(URL));
}

#[test]
fn the_library_uploads_only_by_upload_and_gives_the_links_of_one_press_together() {
    let mut test = Test::new();
    let first = test.capture();
    let second = test.capture();
    test.captures.open_library();
    test.write();
    let revision = |item| Revision { item, output: 0 };
    let on_server = |url: &str| {
        let row = Row {
            url: url.into(),
            ..row("first123")
        };
        (None, list("test@example.test", &[]).link(&row, 0))
    };
    let links = [URL, "b"].map(on_server).into();
    test.library(LibraryCommand::CopyLinks(links));
    assert_eq!(paste(), text(&format!("{URL}\nb")));
    assert!(test.uploads().is_empty());

    let both = vec![revision(first), revision(second)];
    test.library(LibraryCommand::Upload(both.clone()));
    let targets = test.uploads();
    assert_eq!(targets.len(), 2);
    published(targets[0].clone());
    assert_eq!(
        paste(),
        text(&format!("{URL}\nb")),
        "not before the last one"
    );
    notice(Notice::Failed(targets[1].clone(), Failure::Network));
    test.write();
    assert_eq!(paste(), text(URL));
    assert!(ASKED.take().is_empty() && TOLD.take().is_empty());

    // Something newer on the clipboard stays.
    test.library(LibraryCommand::Upload(both[1..].to_vec()));
    foreign();
    published(test.uploads().remove(0));
    test.write();
    assert_eq!(paste(), text("foreign"));
}

#[test]
fn a_link_from_before_an_edit_or_of_another_press_never_reaches_the_clipboard() {
    let mut test = Test::new();
    let mut ids = [test.capture(), test.capture(), test.capture()];
    // The one `edit` is about.
    let edited = test.captures.editors.items()[0];
    ids.sort_by_key(|id| *id != edited);
    ids.swap(0, 1);
    test.captures.open_library();
    test.write();
    let revision = |item| Revision { item, output: 0 };
    let press = |test: &mut Test, ids: &[u64]| {
        let all = ids.iter().copied().map(revision).collect();
        test.library(LibraryCommand::Upload(all));
        test.uploads()
    };
    let ready = |target: &Target, url: &str| {
        let link = Upload {
            public_id: url.into(),
            url: url.into(),
            ..link(target)
        };
        kept(target, &link);
        notice(Notice::LinkReady(target.clone(), link));
    };
    // The second is redacted after its link is there and before that of the first is.
    let before = paste();
    let targets = press(&mut test, &ids[..2]);
    ready(&targets[1], "unredacted");
    test.edit(2, None);
    // This Editor does not draw the edit: its draft would hide the item.
    test.captures.editors.forget(edited);
    notice(Notice::Failed(targets[0].clone(), Failure::Network));
    test.write();
    assert_eq!(paste(), before);

    // Deleted while the other one of the press is on its way.
    let targets = press(&mut test, &[ids[0], ids[2]]);
    ready(&targets[0], "deleted");
    let id = ids[0];
    test.captures.look_up(
        move |history| {
            let gone: Vec<_> = history
                .items()
                .iter()
                .filter(|item| item.meta.created_at == id)
                .flat_map(|item| item.meta.uploads.clone())
                .collect();
            history.forget_links(&gone)
        },
        |_, gone| assert_eq!(gone.unwrap().len(), 1),
    );
    notice(Notice::Failed(targets[1].clone(), Failure::Network));
    test.write();
    assert_eq!(paste(), before, "its page is gone");

    // Two presses: neither gives the links of the other.
    let first = press(&mut test, &ids[..1]);
    let second = press(&mut test, &ids[2..]);
    ready(&second[0], "second");
    test.write();
    assert_eq!(paste(), text("second"));
    ready(&first[0], "first");
    test.write();
    assert_eq!(paste(), text("second"), "newer than the first press");

    // The Library shows the old link until it is told of the edit.
    let old = Upload {
        public_id: "unredacted".into(),
        url: "unredacted".into(),
        ..link(&targets[1])
    };
    test.library(LibraryCommand::CopyLinks(vec![(
        Some(revision(ids[1])),
        old,
    )]));
    assert_eq!(paste(), text("second"));
    assert_eq!(TOLD.take(), ["A capture changed."]);
}

#[test]
fn only_what_the_server_confirms_for_this_act_is_erased_the_rest_goes_to_the_trash() {
    let mine = "test@example.test";
    // Asked for this act and the same; disconnected; no answer; the link deleted elsewhere; a later
    // question without an answer.
    for case in 0..5 {
        TRASHED.set(0);
        let mut test = Test::new();
        test.captures.open_library();
        test.write();
        let hash = format!("{:x}", Sha256::digest([40, 30]));
        let same = || {
            let mut list = list(mine, &["first123"]);
            list.rows[0].sha256 = hash.clone();
            list
        };
        test.captures
            .cloud_read(1, &test.live(), Default::default(), Ok(same()));
        test.write();
        let file = test.root.path().join("first123-new.png");
        fs::write(&file, [40, 30]).unwrap();
        let known = test.captures.list();
        let row = same().rows.remove(0);
        test.captures
            .downloaded(&known, &test.live(), row, Ok((file, FRAME)));
        test.write();
        let all = System::entries(test.writer.history().unwrap(), &known);
        assert!(all[0].safe);
        let safe = vec![all[0].revision().unwrap()];
        let read = |list| {
            let safe = safe.clone();
            test.captures
                .clean_read(2, &test.live(), Default::default(), list, safe, vec![]);
        };
        match case {
            0 => read(Ok(same())),
            1 => {
                test.captures.account(&window::Command::Disconnect);
                let frees = [2, 0];
                let only = vec![];
                test.library(LibraryCommand::CleanUp(library::CleanUp {
                    safe,
                    only,
                    ending: 0,
                    frees,
                }));
            }
            2 => read(Err(Failure::Network)),
            3 => read(Ok(list(mine, &[]))),
            _ => {
                let away = Err(Failure::Network);
                test.captures
                    .cloud_read(3, &test.live(), Default::default(), away);
                read(Ok(same()));
            }
        }
        test.write();
        assert!(test.writer.history().unwrap().items().is_empty());
        assert_eq!(TRASHED.get(), u8::from(case > 0), "{case}");
        TOLD.take();
        ASKED.take();
    }
}

#[test]
fn links_end_by_the_clock_of_the_server() {
    let mut test = Test::new();
    let hour = 3_600_000;
    let mut list = list("test@example.test", &["first123"]);
    // This computer is two hours ahead.
    list.server_now = now() - 2 * hour;
    list.rows[0].expires_at = now() - hour;
    let all = System::entries(test.writer.history().unwrap(), &list);
    assert_eq!(all.len(), 1, "still public");
    assert!(all[0].ends.unwrap() > now());
}

#[test]
fn links_and_the_sign_in_stay_when_the_server_or_the_person_gets_another_address() {
    let mut test = Test::new();
    let target = test.upload();
    published(target);
    test.captures.open_library();
    test.write();
    let mut read = list("test@example.test", &["first123"]);
    read.rows[0].public_id = "capture".into();
    test.captures
        .cloud_read(1, &test.live(), Default::default(), Ok(read));
    test.write();
    let places = |test: &mut Test| -> Vec<_> {
        let list = test.captures.list();
        let all = System::entries(test.writer.history().unwrap(), &list);
        all.iter().map(library::Entry::place).collect()
    };
    assert_eq!(places(&mut test), [Where::Both]);

    let renamed = "https://renamed.example.test";
    assert!(answered_as(0, renamed, SERVER_A, true));
    test.write();
    assert_eq!(places(&mut test), [Where::Both]);
    assert!(matches!(ACCOUNT.take(), Some(Account::Connected(_))));
    // The person got another email address, and connects with it.
    test.captures.account(&window::Command::Disconnect);
    test.captures.account(&window::Command::Connect);
    let renamed_too = Device {
        email: "married@example.test".into(),
        ..device()
    };
    let connected = Ok((renamed_too, SERVER_A.into()));
    test.captures.heard(flow::Event::Connected(1, connected));
    let mut read = list("test@example.test", &["first123"]);
    read.rows[0].public_id = "capture".into();
    test.captures
        .cloud_read(2, &test.live(), Default::default(), Ok(read));
    test.write();
    assert!(
        matches!(ACCOUNT.take(), Some(Account::Connected(email)) if email == "married@example.test")
    );
    assert_eq!(places(&mut test), [Where::Both]);
    let id = test.shown().item;
    MORE.set(true);
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert_eq!(test.deletions().len(), 1, "it is ours to delete");
    MORE.set(false);

    // The same address with another key is another server.
    assert!(answered_as(0, renamed, "another", true));
    test.write();
    assert!(test.captures.list().rows.is_empty());
}

fn row(id: &str) -> Row {
    Row {
        public_id: id.into(),
        url: format!("https://example.test/m/{id}"),
        file_name: "../a:b.png".into(),
        content_type: "image/png".into(),
        size_bytes: 2,
        sha256: String::new(),
        created_at: 5,
        captured_at: None,
        updated_at: None,
        expires_at: now() + 100_000_000_000,
    }
}

fn list(account: &str, rows: &[&str]) -> Cloud {
    Cloud {
        account: account.into(),
        server: SERVER_A.into(),
        read_at: now(),
        server_now: 0,
        space: Default::default(),
        rows: rows.iter().map(|id| row(id)).collect(),
    }
}

#[test]
fn an_edited_old_capture_is_uploaded_with_the_date_of_its_creation() {
    let mut test = Test::new();
    let old = now() - 9 * 24 * 60 * 60 * 1000;
    let history = test.writer.history().unwrap();
    history.add(old, "a.png", FRAME, &[40, 30]).unwrap();
    history.edit(old, Document::default(), &[3, 1]).unwrap();
    test.captures.open_library();
    test.write();
    let revision = Revision {
        item: old,
        output: 1,
    };
    test.library(LibraryCommand::Upload(vec![revision]));
    let sent = test.uploads.try_iter().find_map(|order| match order {
        upload::Order::Upload(request) => Some(request.captured_at),
        _ => None,
    });
    assert_eq!(sent, Some(old));
}

#[test]
fn the_files_of_an_account_are_seen_and_brought_here_only_while_it_is_connected() {
    let mut test = Test::new();
    test.capture();
    test.captures.open_library();
    test.write();
    let read = |test: &mut Test, account, rows: &[&str]| {
        let live = match account == "test@example.test" {
            true => test.live(),
            false => Live::default(),
        };
        let list = Ok(list(account, rows));
        test.captures
            .cloud_read(u64::MAX, &live, Default::default(), list);
        test.write();
    };
    let mine = "test@example.test";
    let entries = |test: &mut Test| {
        let list = test.captures.list();
        System::entries(test.writer.history().unwrap(), &list)
    };
    let places =
        |test: &mut Test| -> Vec<_> { entries(test).iter().map(library::Entry::place).collect() };
    read(&mut test, "other@example.test", &["foreign1"]);
    assert_eq!(places(&mut test), [Where::Local], "an answer that is late");
    read(&mut test, mine, &["first123", "second12"]);
    assert_eq!(
        places(&mut test),
        [Where::Local, Where::Cloud, Where::Cloud]
    );

    let of_mine = test.captures.list();
    let bring = |test: &mut Test, id: &str| {
        let file = test.root.path().join(format!("{id}-new.png"));
        fs::write(&file, [40, 30]).unwrap();
        test.captures
            .downloaded(&of_mine, &test.live(), row(id), Ok((file.clone(), FRAME)));
        test.write();
        assert!(!file.exists());
    };
    // The list was read while it came, and there its link is gone already.
    let known = test.captures.listed();
    bring(&mut test, "first123");
    assert_eq!(places(&mut test)[1], Where::Both);
    test.captures
        .cloud_read(u64::MAX, &test.live(), known, Ok(list(mine, &["second12"])));
    test.write();
    assert_eq!(
        places(&mut test),
        [Where::Local, Where::Local, Where::Cloud]
    );
    let gone = entries(&mut test)[1].revision().unwrap();
    test.captures.clean(vec![], vec![gone]);
    test.write();
    // Deleted elsewhere while it was on its way: it is only here.
    read(&mut test, mine, &["first123"]);
    bring(&mut test, "second12");
    assert_eq!(
        places(&mut test),
        [Where::Local, Where::Local, Where::Cloud]
    );
    let gone = entries(&mut test)[1].revision().unwrap();
    test.captures.clean(vec![], vec![gone]);
    test.write();
    read(&mut test, mine, &["first123", "second12"]);
    bring(&mut test, "first123");
    assert_eq!(places(&mut test), [Where::Local, Where::Both, Where::Cloud]);
    let brought = entries(&mut test).remove(1);
    let file = brought.file.unwrap();
    assert_eq!(file.file_name().unwrap(), "a-b.png");
    assert!(file.starts_with(test.root.path()));
    // It came now, whenever it was made: its time here begins.
    assert!(
        matches!(brought.key, library::Key::Local(id) if now() - id < 60_000) && brought.at == 5
    );

    test.captures.account(&window::Command::Disconnect);
    test.write();
    assert_eq!(places(&mut test), [Where::Local, Where::Local]);
    bring(&mut test, "second12");
    assert_eq!(entries(&mut test).len(), 2);
}

#[test]
fn the_library_copies_one_picture_as_an_image_and_more_as_files() {
    let mut test = Test::new();
    test.capture();
    let first = Revision {
        item: test.captures.editors.items()[0],
        output: 0,
    };
    test.keep(whole(FRAME), Output::Copy);
    let second = test.shown();
    test.captures.open_library();
    test.library(LibraryCommand::Copy(vec![second, first]));
    assert!(matches!(paste(), Board::File(_)));
    test.library(LibraryCommand::Copy(vec![first]));
    test.edit(2, None);
    assert_eq!(paste(), Board::Image(vec![40, 30]));

    let library = LIBRARY.take().unwrap();
    library(LibraryCommand::Copy(vec![second]));
    assert_eq!(paste(), Board::Empty);
    foreign();
    test.write();
    assert_eq!(paste(), text("foreign"));

    library(LibraryCommand::Copy(vec![first]));
    test.write();
    assert_eq!(paste(), Board::Empty);
    assert_eq!(TOLD.take(), ["Could not copy the selection."]);

    library(LibraryCommand::Copy(vec![Revision { output: 1, ..first }]));
    test.write();
    assert_eq!(paste(), Board::Empty);
    assert_eq!(TOLD.take(), ["A capture changed."]);
}

#[test]
fn a_deletion_takes_the_windows_and_the_uploads_after_a_question() {
    let mut test = Test::new();
    test.captures.open_library();
    let target = test.upload();
    let id = test.shown().item;
    test.captures.open_editor(Some(id));
    test.write();
    let editor = test.captures.editors.get(id).unwrap();
    assert_eq!(ENTRIES.get(), 1);

    ANSWER.set(false);
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert_eq!(
        ASKED.take(),
        [
            "Delete this capture? The local copy moves to the Trash. Files saved elsewhere stay. \
             Uploads in progress will be canceled."
        ]
    );
    assert!(editor.is_open() && ENTRIES.get() == 1);

    ANSWER.set(true);
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert!(!editor.is_open() && ENTRIES.get() == 0);
    let before = paste();
    published(target);
    assert_eq!(paste(), before);
    assert_eq!(fs::read_dir(test.root.path()).unwrap().count(), 0);
    test.keep(whole(FRAME), Output::Copy);
    ASKED.take();
    let id = test.shown().item;
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert!(ASKED.take().is_empty() && ENTRIES.get() == 0);
}

#[test]
fn focus_reads_the_library_again_only_when_it_is_out_of_date() {
    let mut test = Test::new();
    test.keep(whole(FRAME), Output::Copy);
    TODAY.replace("Thu, Dec 31, 2026".into());
    test.captures.open_library();
    test.write();
    let mut reads = |stale| {
        ENTRIES.set(0);
        test.library(LibraryCommand::Focused { stale });
        ENTRIES.get() > 0
    };
    assert!(!reads(false));
    assert!(reads(true));
    TODAY.replace("Fri, Jan 1, 2027".into());
    assert!(reads(false));
    assert!(!reads(false));
}

impl Test {
    /// In the history, as after an upload.
    fn linked(&mut self, change: impl Fn(&mut Upload)) -> (u64, Upload) {
        let target = self.upload();
        let mut link = link(&target);
        change(&mut link);
        let save = upload::Save {
            output: target.output.clone(),
            upload: link.clone(),
        };
        let (done, saved) = channel();
        self.captures.send(Order::SaveUpload(save, done));
        self.write();
        assert!(saved.recv().unwrap().unwrap());
        notice(Notice::LinkReady(target, link.clone()));
        let id = self.shown().item;
        self.touch();
        (id, link)
    }

    fn deletions(&mut self) -> Vec<(Vec<Upload>, upload::Deleted)> {
        self.write();
        let orders = self.uploads.try_iter();
        orders
            .filter_map(|order| match order {
                upload::Order::Delete(links, done) => Some((links, done)),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn the_copy_on_the_server_goes_only_when_chosen_and_is_not_called_deleted_before() {
    let mut test = Test::new();
    test.captures.open_library();
    let (kept, _) = test.linked(|_| {});
    let (gone, link) = test.linked(|_| {});
    let (foreign, _) = test.linked(|link| link.account = "other@example.test".into());
    // By the date known here: the web can have extended it.
    let (past, extended) = test.linked(|link| {
        link.public_id = "extended".into();
        link.expires_at = 1;
    });

    test.library(LibraryCommand::Delete(vec![kept], vec![]));
    assert!(ASKED.take()[0].ends_with(
        "Delete Local Copy: the link stays active.\nDelete Local and Cloud: the link is deleted permanently."
    ));
    assert!(test.deletions().is_empty(), "here only");

    MORE.set(true);
    test.library(LibraryCommand::Delete(vec![past], vec![]));
    let asked = ASKED.take();
    assert!(asked[0].contains("Delete Local Copy: the link stays as it is."));
    assert!(!asked[0].contains("active"));
    let [(links, done)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    assert_eq!(links, [extended]);
    done(Vec::new(), None);
    test.library(LibraryCommand::Delete(vec![gone, foreign], vec![]));
    let asked = ASKED.take();
    assert!(asked[0].contains(
        "Local and Cloud: links for shown@example.test on example.test are deleted permanently."
    ));
    assert!(asked[0].contains("Links from another account or server stay."));
    assert_eq!(ENTRIES.get(), 0, "before the server answers");
    let [(links, done)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    assert_eq!(links, std::slice::from_ref(&link));
    assert!(!test.captures.uploads.borrow().has_work());
    assert!(test.captures.may_quit());
    assert!(ASKED.take()[0].starts_with("Links are still being deleted."));

    done(links, Some(Failure::Network));
    assert!(ASKED.take()[0].starts_with("The link may still work."));
    let [(again, done)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    assert_eq!(again, [link]);
    done(Vec::new(), None);
    assert!(ASKED.take().is_empty() && TOLD.take().is_empty());
    assert!(test.captures.may_quit() && ASKED.take().is_empty());

    let (foreign, _) = test.linked(|link| link.server = "https://other.example.test".into());
    test.library(LibraryCommand::Delete(vec![foreign], vec![]));
    assert!(ASKED.take()[0].contains("not signed in"));
    assert!(test.deletions().is_empty());
}

#[test]
fn an_upload_that_ends_under_the_question_keeps_its_link_here_only() {
    let mut test = Test::new();
    test.captures.open_library();
    let target = test.upload();
    let id = test.shown().item;
    let (output, upload) = (target.output.clone(), link(&target));
    let (done, saved) = channel();
    let save = Order::SaveUpload(upload::Save { output, upload }, done);
    PENDING.replace(Some(Box::new(move || {
        System::with(|captures| captures.send(save));
        published(target);
    })));
    MEANWHILE.set(Some(|| PENDING.take().unwrap()()));
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert!(ASKED.take()[0].contains("will be canceled"));
    assert!(saved.recv().unwrap().unwrap());
    assert_eq!(paste(), Board::Empty);
    assert_eq!(ENTRIES.get(), 0);
    assert!(test.deletions().is_empty(), "its link was given out");
}

#[test]
fn a_deleted_link_is_forgotten_only_after_the_server_deleted_it() {
    let mut test = Test::new();
    test.captures.open_library();
    let (id, link) = test.linked(|_| {});
    let kept = |test: &Test| {
        let file = test.root.path().join(id.to_string()).join("meta.json");
        Meta::load(&file).unwrap().uploads
    };
    test.library(LibraryCommand::DeleteLinks {
        links: vec![link.clone()],
        older: false,
        stay: 0,
    });
    let [(links, done)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    ANSWER.set(false);
    done(links.clone(), Some(Failure::Network));
    test.write();
    assert_eq!(kept(&test), std::slice::from_ref(&link));

    ANSWER.set(true);
    test.library(LibraryCommand::DeleteLinks {
        links: vec![link.clone()],
        older: false,
        stay: 0,
    });
    let [(_, done)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    done(Vec::new(), None);
    test.write();
    assert!(kept(&test).is_empty());
    assert!(test.says("Link deleted") && test.says("Upload"));
}

#[test]
fn quitting_waits_for_a_trim_whose_upload_has_not_begun() {
    let mut test = Test::new();
    let job = test.record();
    test.finish(job);
    let trim = test.recording();
    trim.update(|trim| trim.event(&Event::Perform("edit.upload"), &RecordingCanvas::default()));
    ANSWER.set(false);
    assert!(!test.captures.may_quit());
    assert!(ASKED.take().is_empty());
    assert_eq!(
        TOLD.take(),
        [concat!(env!("APP_NAME"), " is still saving.")]
    );
    // The system does not ask first; the second one is ordered by the answer to the first.
    trim.update(|trim| trim.event(&Event::Perform("edit.copy"), &RecordingCanvas::default()));
    assert!(!test.captures.saved_all(QUIT_TIMEOUT));
    TOLD.take();
    trim.update(|trim| trim.stored(Err("Not saved")));
    assert!(test.captures.may_quit());
}

#[test]
fn an_upload_asked_for_during_an_export_is_not_for_the_account_that_came_since() {
    let mut test = Test::new();
    let job = test.record();
    test.finish(job);
    let trim = test.recording();
    let item = test.writer.history().unwrap().items()[0].clone();
    let id = item.meta.created_at;
    let asks = |effects: Vec<Effect<trim::Command>>| {
        let mut stores = Vec::new();
        for effect in effects {
            match effect {
                Effect::Command(trim::Command::Store(store)) => stores.push(store),
                Effect::Command(asked) => {
                    System::with(|captures| captures.trimmed(&trim, id, asked));
                }
                _ => {}
            }
        }
        stores.pop()
    };
    let press = |id| {
        let event = Event::Perform(id);
        let effects = trim
            .0
            .borrow_mut()
            .event(&event, &RecordingCanvas::default());
        asks(effects)
    };
    assert!(press("edit.save").is_some());
    assert!(press("edit.upload").is_none());
    test.captures.account(&window::Command::Disconnect);
    test.captures.account(&window::Command::Connect);
    let other = Device {
        account_id: "other@example.test".into(),
        ..device()
    };
    test.captures
        .heard(flow::Event::Connected(1, Ok((other, SERVER_A.into()))));
    assert!(test.captures.uploads.borrow().live().is_some());
    let answered = trim.0.borrow_mut().stored(Ok((item, Ok(false))));
    let store = asks(answered).unwrap();
    test.captures.trim(id, &store, |stored| {
        test.captures.send(Order::Trim(TrimOrder {
            id,
            range: store.range,
            export: Ok(None),
            hand_out: Some(store.label.clone()),
            hold: Hold::default(),
            stored,
        }));
    });
    assert!(test.uploads().is_empty());
    assert!(said(&trim, "Account changed"));
}

#[test]
fn a_link_that_could_not_be_copied_is_offered_in_the_window() {
    let mut test = Test::new();
    let target = test.upload();
    REFUSES.set(true);
    published(target);
    assert!(test.says("Copy") && !test.says("Copied"));
}

#[test]
fn a_recording_is_discarded_after_a_question_and_never_once_it_is_stopped() {
    let test = Test::new();
    let begin = |ago| {
        let stored = Box::new(|_, _, _| {});
        let (orders, history) = (channel().0, test.root.path().into());
        let (job, link) = recorder::Job::new(System, history, orders, Format::Mp4, stored);
        let mut flow = test.captures.recording.borrow_mut();
        *flow = recorder::Flow::new(System);
        flow.begin((), link, &Recording::default());
        flow.began(ago);
        job
    };
    let runs = || test.captures.recording.borrow().running().is_some();
    let long = Duration::from_secs(4);

    let _job = begin(Duration::from_secs(1));
    recorder::discard(&test.captures);
    assert!(!runs() && ASKED.take().is_empty());

    let _job = begin(long);
    ANSWER.set(false);
    recorder::discard(&test.captures);
    assert!(runs(), "kept");
    ANSWER.set(true);
    recorder::discard(&test.captures);
    assert!(!runs());
    assert_eq!(ASKED.take().len(), 2);

    let _job = begin(long);
    MEANWHILE.set(Some(|| {
        System::with(|captures| captures.recording.borrow_mut().stop());
    }));
    recorder::discard(&test.captures);
    let claim = test.captures.recording.borrow_mut().claim();
    assert!(
        claim.is_some(),
        "stopped under the question: the file follows"
    );
    ASKED.take();
}

fn answered(id: u64, address: &str, known: bool) -> bool {
    answered_as(id, address, address, known)
}

fn answered_as(id: u64, address: &str, key: &str, known: bool) -> bool {
    let info = serde_json::json!({"api": {"min": 1, "max": 1}, "name": "Own", "maxFileBytes": 9,
        "maxExpiryDays": 90, "key": key});
    let info = known.then(|| serde_json::from_value(info).unwrap());
    let info = info.ok_or("Cannot reach the server.");
    let event = flow::Event::Checked(id, address.into(), info);
    System::with(|captures| captures.heard(event));
    let told = CHECKED.take();
    assert_eq!(SERVER.take().is_some(), told == Some(Ok(())));
    told == Some(Ok(()))
}

#[test]
fn an_upload_without_a_server_waits_for_one_and_ends_with_the_settings() {
    let mut test = Test::on(None);
    test.keep(whole(FRAME), Output::Upload);
    assert_eq!(SETUP.take(), 1);
    assert!(!answered(0, SERVER_A, false));
    assert!(test.uploads().is_empty(), "nowhere to go");
    assert!(answered(0, SERVER_A, true));
    let [target] = &test.uploads()[..] else {
        panic!("the upload goes on");
    };
    published(target.clone());
    assert_eq!(paste(), text(URL));

    let mut test = Test::on(None);
    test.keep(whole(FRAME), Output::Upload);
    test.captures.account(&window::Command::CancelConnect);
    CHECKED.take();
    assert!(test.says("Not uploaded") && test.captures.may_quit());
    assert!(answered(1, SERVER_A, true));
    assert!(test.uploads().is_empty(), "closing the settings drops it");
}

#[test]
fn the_server_changes_after_its_answer_and_never_under_an_upload() {
    let mut test = Test::new();
    let target = test.upload();
    let keep = |test: &Test, target: &Target, server: &str| {
        let upload = Upload {
            server: server.into(),
            ..link(target)
        };
        let (output, done) = (target.output.clone(), channel().0);
        let save = upload::Save { output, upload };
        test.captures.send(Order::SaveUpload(save, done));
        notice(Notice::LinkReady(target.clone(), link(target)));
    };
    // A check of the built-in one keeps its limits too.
    let first = crate::brand::SERVER.unwrap_or(SERVER_A);
    let second = "https://own.test";
    assert!(!answered(0, first, true), "an upload is in work");
    keep(&test, &target, first);
    assert!(!answered(0, first, false), "no answer");
    assert!(!answered(7, first, true), "of an older check");
    assert!(answered(0, first, true));

    let revision = test.shown();
    test.captures.upload(revision, None, false, None, None);
    assert!(!answered(0, second, true), "the history is being read");
    let target = test.uploads().remove(0);
    keep(&test, &target, first);
    test.write();

    let stored = Box::new(|_, _, _| {});
    let (orders, history) = (channel().0, test.root.path().into());
    let (_job, link) = recorder::Job::new(System, history, orders, Format::Mp4, stored);
    let recording = &test.captures.recording;
    recording
        .borrow_mut()
        .begin((), link, &Recording::default());
    assert!(!answered(0, second, true), "a recording is on");
    recording.replace(recorder::Flow::new(System));
    assert!(answered(0, second, true));

    // The same account there: the link is not of this server.
    test.captures.upload(revision, None, true, None, None);
    let target = test.uploads().remove(0);
    keep(&test, &target, second);
    test.write();
    // Older than the link of the other one.
    assert!(answered(0, first, true));
    test.captures.upload(revision, None, true, None, None);
    assert!(test.uploads().is_empty());
}

#[test]
fn a_redaction_just_drawn_is_in_the_history_when_its_window_closes() {
    let mut test = Test::new();
    let text = RecordingCanvas::default();
    let (width, height) = (400, 200);
    let frame = PixelSize { width, height };
    let drawn = Drawn::default();
    let captures = &test.captures;
    captures.keep(7, blank(frame), 1.0, whole(frame), drawn, Output::Copy);
    test.write();
    let (Revision { item: id, .. }, host) = test.window();
    let modifiers = Modifiers::default();
    let button = Button::Primary;
    let at = |x, y| Point::new(500.0 + x, 300.0 + y);
    let events = [
        Event::View(View {
            size: Size {
                width: 1000.0,
                height: 600.0,
            },
            scale: 1.0,
            dark: false,
        }),
        Event::KeyDown {
            key: Key::KeyB,
            repeat: false,
            modifiers,
            sign: None,
        },
        Event::PointerDown {
            at: at(-40.0, -20.0),
            button,
            clicks: 1,
            modifiers,
        },
        Event::PointerMove {
            at: at(40.0, 20.0),
            modifiers,
        },
        Event::PointerUp {
            at: at(40.0, 20.0),
            button,
            modifiers,
        },
    ];
    for event in events {
        host.update(|editor| editor.event(&event, &text));
    }
    let closing = host.0.borrow_mut().close(&text);
    for effect in closing {
        if let Effect::Command(command) = effect {
            EDIT.with_borrow(|edit| edit[&id](&host, command));
        }
    }
    test.write();
    let meta = test.root.path().join(id.to_string()).join("meta.json");
    let meta: Meta = serde_json::from_slice(&fs::read(meta).unwrap()).unwrap();
    let [mark] = &meta.document.annotations[..] else {
        panic!("one mark");
    };
    assert!(matches!(mark.shape, Shape::Redact { .. }));
    assert_eq!((meta.rev, meta.output_rev), (1, 1));
}

#[test]
fn an_upload_asked_for_is_waited_for_before_it_is_in_the_queue() {
    let mut test = Test::new();
    let id = test.capture();
    assert_eq!(test.captures.busy(false, false), None);
    test.order(2, Some(Output::Upload));
    assert_eq!(test.captures.busy(false, false), Some(Busy::Uploading));
    ANSWER.set(false);
    assert!(!test.captures.may_quit());
    ANSWER.set(true);
    // This Editor does not draw the edit: its draft would hide the item.
    test.captures.editors.forget(id);
    let [target] = &test.uploads()[..] else {
        panic!("one upload");
    };
    assert_eq!(test.captures.busy(false, false), Some(Busy::Uploading));
    published(target.clone());
    assert_eq!(test.captures.busy(false, false), None);
}

impl Test {
    /// The button in the window of the capture `id`.
    fn delete_in_window(&mut self, id: u64) -> bool {
        let place = self.captures.place(id).unwrap();
        match &place {
            Place::Editor(editor) => {
                self.captures
                    .edited(editor, id, &blank(FRAME), 1.0, EditorCommand::Delete)
            }
            Place::Trim(trim) => self.captures.trimmed(trim, id, trim::Command::Delete),
        }
        self.write();
        !place.is_open()
    }

    fn has(&mut self, id: u64) -> bool {
        let mut items = self.writer.history().unwrap().items().iter();
        items.any(|item| item.meta.created_at == id)
    }
}

#[test]
fn the_first_window_deletes_the_capture_and_its_links_without_a_question() {
    let mut test = Test::new();
    let id = test.capture();
    assert!(test.delete_in_window(id) && !test.has(id));
    assert_eq!(paste(), Board::Empty);

    let (id, link) = test.linked(|_| {});
    assert!(test.delete_in_window(id) && !test.has(id));
    let [(links, done)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    assert_eq!(links, std::slice::from_ref(&link));
    assert!(ASKED.take().is_empty() && TOLD.take().is_empty());
    assert_eq!(paste(), Board::Empty);
    // The server cannot be reached.
    done(links, Some(Failure::Network));
    assert!(ASKED.take()[0].starts_with("The link may still work."));
    assert_eq!(test.deletions().len(), 1, "tried again");

    // Of an account that is not here.
    let (id, _) = test.linked(|link| link.account = "other@example.test".into());
    assert!(test.delete_in_window(id));
    assert!(test.deletions().is_empty() && ASKED.take().is_empty());
    assert_eq!(TOLD.take(), ["A link still works."]);

    let job = test.record();
    test.finish(job);
    let id = test.recording().0.borrow().revision().item;
    assert!(test.delete_in_window(id) && !test.has(id));
    assert!(ASKED.take().is_empty());
}

#[test]
fn a_window_opened_again_asks_before_it_deletes() {
    let mut test = Test::new();
    for linked in [false, true] {
        let id = if linked {
            test.linked(|_| {}).0
        } else {
            test.capture()
        };
        test.captures.place(id).unwrap().close();
        test.captures.open_editor(Some(id));
        test.write();
        ANSWER.set(false);
        MORE.set(false);
        assert!(!test.delete_in_window(id) && test.has(id));
        assert!(ASKED.take()[0].starts_with("Delete this capture?"));
        ANSWER.set(true);
        MORE.set(true);
        assert!(test.delete_in_window(id) && !test.has(id));
        assert_eq!(ASKED.take().len(), 1);
        assert_eq!(test.deletions().len(), usize::from(linked));
    }
}

#[test]
fn an_upload_that_arrives_after_its_capture_was_deleted_goes_too() {
    let mut test = Test::new();
    let target = test.upload();
    let id = test.shown().item;
    // In the history, and not told of yet.
    kept(&target, &link(&target));
    assert!(test.delete_in_window(id));
    notice(Notice::LinkReady(target.clone(), link(&target)));
    let [(links, _)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    assert_eq!(links[0].public_id, link(&target).public_id);
    assert!(TOLD.take().is_empty() && ASKED.take().is_empty());
}

#[test]
fn a_window_stays_when_the_trash_refuses() {
    let mut test = Test::new();
    let (id, link) = test.linked(|_| {});
    REFUSES_TRASH.set(true);
    let editor = test.window().1;
    assert!(!test.delete_in_window(id) && test.has(id));
    assert!(test.says("Could not delete") && !test.says("Try Again"));
    assert!(editor.0.borrow().deletes());

    test.captures.open_library();
    MORE.set(true);
    test.library(LibraryCommand::Delete(vec![id], vec![]));
    assert!(test.has(id) && test.deletions().is_empty());
    let kept = &test.writer.history().unwrap().items()[0];
    assert_eq!(kept.meta.uploads, [link]);
}

#[test]
fn who_connects_under_the_question_loses_no_link() {
    let mut test = Test::new();
    let (id, _) = test.linked(|link| link.account = "other@example.test".into());
    test.captures.place(id).unwrap().close();
    test.captures.open_editor(Some(id));
    test.write();
    ANSWER.set(true);
    MEANWHILE.set(Some(|| {
        System::with(|captures| {
            let mut other = device();
            other.account_id = "other@example.test".into();
            captures.account(&window::Command::Disconnect);
            captures.account(&window::Command::Connect);
            captures.heard(flow::Event::Connected(1, Ok((other, SERVER_A.into()))));
        });
    }));
    assert!(test.delete_in_window(id) && !test.has(id));
    let owner = test.captures.uploads.borrow().owner();
    assert_eq!(owner.unwrap().account, "other@example.test");
    assert!(test.deletions().is_empty());
}

#[test]
fn a_capture_is_not_deleted_under_its_save_as() {
    let mut test = Test::new();
    test.capture();
    let deletes = |test: &Test| test.window().1.0.borrow().deletes();
    MEANWHILE.set(Some(|| {
        System::with(|captures| {
            let id = captures.editors.items()[0];
            assert!(!captures.editors.get(id).unwrap().0.borrow().deletes());
        });
    }));
    test.edit(6, Some(Output::Save));
    assert_eq!(DIALOGS.take(), 1);
    assert!(deletes(&test), "canceled");

    let folder = tempfile::tempdir().unwrap();
    SAVE_TO.replace(Some(folder.path().join("a.png")));
    test.edit(7, Some(Output::Save));
    // The answer of the thread that writes does not arrive here.
    assert!(!deletes(&test));
    let shown = test.shown();
    test.captures
        .exported(&vec![(shown, PathBuf::new(), Hold::default())]);
    assert!(deletes(&test), "written");
}

#[test]
fn a_link_that_came_under_a_refused_deletion_is_told() {
    // Before the refusal is known, and after it.
    for early in [true, false] {
        let mut test = Test::new();
        let target = test.upload();
        let id = test.shown().item;
        kept(&target, &link(&target));
        let editor = test.window().1;
        test.captures
            .edited(&editor, id, &blank(FRAME), 1.0, EditorCommand::Delete);
        // The question of the button, not yet the Trash.
        test.writer.run(test.orders.try_recv().unwrap());
        while let Ok(order) = test.orders.try_recv() {
            if early && matches!(order, Order::Delete(..)) {
                notice(Notice::LinkReady(target.clone(), link(&target)));
                assert!(TOLD.take().is_empty());
            }
            REFUSES_TRASH.set(true);
            test.writer.run(order);
        }
        if !early {
            notice(Notice::LinkReady(target.clone(), link(&target)));
        }
        assert!(test.has(id));
        let told = "The upload finished before it could be canceled.";
        assert_eq!(TOLD.take(), [told]);
    }
}

#[test]
fn a_deleted_capture_leaves_the_clipboard_and_nothing_else_does() {
    let mut test = Test::new();
    let id = test.capture();
    foreign();
    assert!(test.delete_in_window(id));
    assert_eq!(paste(), text("foreign"));

    let first = test.capture();
    let second = test.capture();
    assert!(test.delete_in_window(first));
    assert_eq!(paste(), Board::Image(vec![40, 30]), "of another capture");

    // Asked, and canceled first.
    test.captures.place(second).unwrap().close();
    test.captures.open_editor(Some(second));
    test.write();
    test.edit(4, Some(Output::Copy));
    ANSWER.set(false);
    assert!(!test.delete_in_window(second));
    assert_eq!(paste(), picture(4));
    ANSWER.set(true);
    assert!(test.delete_in_window(second));
    assert_eq!(paste(), Board::Empty);

    let job = test.record();
    test.finish(job);
    let id = test.recording().0.borrow().revision().item;
    assert!(matches!(paste(), Board::File(_)));
    assert!(test.delete_in_window(id));
    assert_eq!(paste(), Board::Empty);
}

#[test]
fn several_captures_leave_the_clipboard_only_together() {
    let mut test = Test::new();
    let ids = [test.capture(), test.capture()];
    test.captures.open_library();
    test.write();
    let revision = |item| Revision { item, output: 0 };
    test.library(LibraryCommand::Copy(ids.map(revision).into()));
    let copied = paste();
    assert!(matches!(copied, Board::File(_)));
    test.library(LibraryCommand::Delete(vec![ids[0]], Vec::new()));
    assert!(!test.has(ids[0]));
    assert_eq!(paste(), copied);

    let ids = [ids[1], test.capture()];
    test.library(LibraryCommand::Copy(ids.map(revision).into()));
    test.library(LibraryCommand::Delete(ids.into(), Vec::new()));
    assert!(!test.has(ids[1]));
    assert_eq!(paste(), Board::Empty);
}

#[test]
fn a_copy_still_being_made_does_not_land_after_the_deletion() {
    let mut test = Test::new();
    let id = test.capture();
    test.order(4, Some(Output::Copy));
    // The answer to the press comes before the picture is there.
    let late = test.orders.try_recv().unwrap();
    assert!(matches!(late, Order::Edit(_)));
    test.captures.take_back(&[id]);
    test.writer.run(late);
    assert_eq!(paste(), Board::Empty);

    test.order(5, Some(Output::Copy));
    assert!(test.delete_in_window(id));
    assert_eq!(paste(), Board::Empty);
}

#[test]
fn an_output_has_the_name_it_was_asked_for_with_or_stays_here() {
    let mut test = Test::new();
    let id = test.capture();
    let (_, host) = test.captures.editors.0.borrow()[0].clone();
    let ask = |asked| EDIT.with_borrow(|edit| edit[&id](&host, asked));
    let store = |output, label: &Label| {
        ask(EditorCommand::Store {
            document: Document::default(),
            output: Some(output),
            label: label.clone(),
        });
    };
    let label = |name: &str| Label::new(name.into());
    SAVE_TO.replace(Some(test.root.path().into()));
    let saved = |test: &Test, name: &str| test.root.path().join(name).exists();

    let orders = label("Orders");
    ask(EditorCommand::Rename(orders.clone()));
    store(Output::Save, &orders);
    store(Output::Upload, &orders);
    ask(EditorCommand::Rename(label("Later")));
    let [target] = &test.uploads()[..] else {
        panic!("one upload");
    };
    assert!(target.output.ends_with("0/Orders.png") && saved(&test, "Orders.png"));
    assert!(!saved(&test, "Later.png"));
    assert_eq!(test.writer.history().unwrap().items()[0].name(), "Later");
}

#[test]
fn a_name_that_was_not_stored_stops_its_outputs_and_no_edit() {
    for output in [Output::Save, Output::Upload] {
        let mut test = Test::new();
        let id = test.capture();
        let (_, host) = test.captures.editors.0.borrow()[0].clone();
        let ask = |asked| EDIT.with_borrow(|edit| edit[&id](&host, asked));
        SAVE_TO.replace(Some(test.root.path().into()));
        let public = Label::new("Public".into());
        ask(EditorCommand::Rename(public.clone()));
        let blocked = test.root.path().join(format!("{id}/meta.json.tmp"));
        fs::create_dir(&blocked).unwrap();
        test.writer.run(test.orders.try_recv().unwrap());
        fs::remove_dir(&blocked).unwrap();
        assert!(test.says("Rename failed"));

        let store = |output_size, output, label| {
            let document = Document {
                output_size,
                ..Document::default()
            };
            ask(EditorCommand::Store {
                document,
                output,
                label,
            });
        };
        store(None, Some(output), public.clone());
        assert!(test.uploads().is_empty());
        let names = fs::read_dir(test.root.path()).unwrap();
        assert_eq!(names.count(), 1, "nothing is saved beside the capture");
        store(None, Some(Output::Upload), Label::new("a".into()));
        assert_eq!(test.uploads().len(), 1, "asked again, under the old name");
        store(Some(FRAME), Some(Output::Save), public);
        test.write();
        assert_eq!(test.writer.history().unwrap().items()[0].meta.rev, 1);
    }
}

/// For the `attempt`th time.
fn connect(attempt: u64, account: &str) {
    System::with(|captures| {
        captures.account(&window::Command::Disconnect);
        captures.account(&window::Command::Connect);
        let device = Device {
            account_id: account.into(),
            token: "another".into(),
            ..device()
        };
        let connected = Ok((device, SERVER_A.into()));
        captures.heard(flow::Event::Connected(attempt, connected));
    });
}

#[test]
fn an_upload_is_only_for_the_sign_in_it_was_asked_for_with() {
    let mut test = Test::new();
    let id = test.capture();
    test.captures.open_library();
    test.write();
    let upload = || {
        let revision = Revision {
            item: id,
            output: 0,
        };
        let asked = LibraryCommand::Upload(vec![revision]);
        LIBRARY.with_borrow(|library| library.as_ref().unwrap()(asked));
    };
    upload();
    connect(1, "other@example.test");
    assert!(test.uploads().is_empty());

    // From the window, its edit not written yet.
    test.order(2, Some(Output::Upload));
    connect(2, "test@example.test");
    assert!(test.uploads().is_empty());
    assert!(test.says("Account changed"));
    // Nor does it open a new sign-in.
    test.order(3, Some(Output::Upload));
    test.captures.account(&window::Command::Disconnect);
    ACCOUNT.take();
    assert!(test.uploads().is_empty());
    assert!(!matches!(ACCOUNT.take(), Some(Account::Connecting)));
}

/// What the person does in a window of 800 × 500.
fn act(editor: &Host<Editor>, events: Vec<Event>) -> Vec<EditorCommand> {
    let size = Size {
        width: 800.0,
        height: 500.0,
    };
    let view = Event::View(View {
        size,
        ..View::default()
    });
    let mut asked = Vec::new();
    editor.update(|editor| {
        for event in [view].into_iter().chain(events) {
            asked.extend(editor.event(&event, &RecordingCanvas::default()));
        }
        Vec::new()
    });
    let commands = asked.into_iter().filter_map(|effect| match effect {
        Effect::Command(command) => Some(command),
        _ => None,
    });
    commands.collect()
}

fn drag(from: Point, to: Point) -> Vec<Event> {
    let (button, modifiers) = (Button::Primary, Modifiers::default());
    vec![
        Event::PointerDown {
            at: from,
            button,
            clicks: 1,
            modifiers,
        },
        Event::PointerMove { at: to, modifiers },
        Event::PointerUp {
            at: to,
            button,
            modifiers,
        },
    ]
}

#[test]
fn the_library_saves_only_what_the_window_shows() {
    let folder = tempfile::tempdir().unwrap();
    SAVE_TO.replace(Some(folder.path().into()));
    let mut test = Test::new();
    test.capture();
    test.captures.open_library();
    test.write();
    let (revision, host) = test.window();
    // Drawn, and not stored yet.
    act(
        &host,
        drag(Point::new(390.0, 240.0), Point::new(410.0, 255.0)),
    );
    assert!(!host.0.borrow().shows(&Document::default()));
    test.library(LibraryCommand::Save(vec![revision]));
    assert_eq!(TOLD.take(), ["A capture changed."]);
    assert!(files(folder.path()).is_empty());
}

#[test]
fn a_capture_stays_until_its_copy_is_written() {
    let folder = tempfile::tempdir().unwrap();
    SAVE_TO.replace(Some(folder.path().into()));
    let mut test = Test::new();
    let old = now() - 2 * 24 * 60 * 60 * 1000;
    let history = test.writer.history().unwrap();
    history.add(old, "a.png", FRAME, &[40, 30]).unwrap();
    test.captures.open_library();
    let turn = test.captures.turn.clone();
    let slow = turn.lock().unwrap();
    let asked = LibraryCommand::Save(vec![Revision {
        item: old,
        output: 0,
    }]);
    LIBRARY.with_borrow(|library| library.as_ref().unwrap()(asked));
    while let Ok(order) = test.orders.try_recv() {
        test.writer.run(order);
    }
    test.writer.history().unwrap().set_retention(1, now());
    assert!(test.has(old));
    LIBRARY.with_borrow(|library| {
        library.as_ref().unwrap()(LibraryCommand::Delete(vec![old], Vec::new()));
    });
    while let Ok(order) = test.orders.try_recv() {
        test.writer.run(order);
    }
    assert!(test.has(old));
    assert_eq!(TOLD.take(), ["Nothing was deleted."]);
    drop(slow);
    assert!(test.captures.exports.wait(QUIT_TIMEOUT));
    assert_eq!(files(folder.path())["a.png"], [40, 30]);
    test.writer.history().unwrap().set_retention(1, now());
    assert!(!test.has(old));
}

#[test]
fn quitting_asks_from_the_consent_to_delete_a_link_to_the_answer_of_the_server() {
    let mut test = Test::new();
    let (id, _) = test.linked(|_| {});
    let editor = test.window().1;
    ANSWER.set(false);
    let quits = || System::with(|captures| assert!(!captures.may_quit()));
    test.captures
        .edited(&editor, id, &blank(FRAME), 1.0, EditorCommand::Delete);
    while let Ok(order) = test.orders.try_recv() {
        quits();
        test.writer.run(order);
    }
    quits();
    let [(_, done)] = <[_; 1]>::try_from(test.deletions()).ok().unwrap();
    done(Vec::new(), None);
    assert!(test.captures.may_quit());
}

#[test]
fn a_link_is_copied_as_the_server_has_it_now_and_not_past_its_end() {
    let mut test = Test::new();
    let (id, old) = test.linked(|_| {});
    test.captures.open_library();
    test.write();
    let read = |test: &mut Test, turn, expires_at| {
        let mut list = list("test@example.test", &["capture"]);
        list.rows[0].url = "https://new.example.test/m/capture".into();
        list.rows[0].expires_at = expires_at;
        let known = ["capture".to_owned()].into();
        test.captures
            .cloud_read(turn, &test.live(), known, Ok(list));
        test.write();
    };
    let (revision, host) = test.window();
    let copy = |test: &mut Test| {
        let asked = EditorCommand::CopyLink(revision, old.clone());
        EDIT.with_borrow(|edit| edit[&id](&host, asked));
        test.write();
    };
    read(&mut test, 1, now() + 1_000_000);
    copy(&mut test);
    assert_eq!(paste(), text("https://new.example.test/m/capture"));

    // The writer has not forgotten it yet.
    read(&mut test, 2, now() - 1);
    foreign();
    copy(&mut test);
    assert_eq!(paste(), text("foreign"));
}

#[test]
fn only_a_web_address_is_opened() {
    let test = Test::new();
    test.captures.open_link("file:///etc/hosts");
    assert_eq!(TOLD.take(), ["Could not open your browser."]);
    test.captures.open_link(URL);
    assert!(TOLD.take().is_empty());
}
