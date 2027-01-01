//! What becomes of a capture: its window, the clipboard, its files. On the main thread.

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::canvas::{Image, TextMeasure};
use crate::cloud::List;
use crate::cloud::sync::Sync;
use crate::document::{in_points, whole};
use crate::editor::trim::{self, Exports, Trim};
use crate::editor::{Command as EditorCommand, Editor, Output};
use crate::geometry::PixelRect;
use crate::history::writer::{
    self, Capture, Change, Edit, Found, Handed, HandedOut, Opened, Order, Stored, changed, drain,
};
use crate::history::{History, Hold, Item, Label, Revision};
use crate::keymap::Keymap;
use crate::library::window::Done;
use crate::library::{Command as LibraryCommand, Entry, Library};
use crate::overlay::Drawn;
use crate::recorder;
use crate::saved::{self, Target, Wanted};
use crate::settings::window::Account;
use crate::surface::{Clip, Surface, Window};
use crate::tools::ToolSettings;
use crate::upload::flow::{self, Flow};
use crate::upload::server::{Choice, Server};
use crate::upload::ways::Ways;
use crate::upload::{Live, Status, service};

const UPLOAD_CANCELLED: Status = Status::Failed("Upload canceled: capture changed");

pub const QUIT_TIMEOUT: Duration = Duration::from_secs(5);

type Claim<S> = <S as writer::Shell>::Claim;

pub trait Shell: flow::Shell + recorder::Shell {
    type Host<T: Surface + 'static>: Window<T>;
    type Display: Copy + Send + 'static;

    /// Runs `act` on the one of this process.
    fn with(act: impl FnOnce(&Captures<Self>));
    fn text(&self) -> Option<Rc<dyn TextMeasure>>;
    /// The one with the pointer.
    fn display(&self) -> Option<Self::Display>;
    /// `None`: the user is told.
    /// On `display`, else on that of the active window; it takes the keyboard.
    fn open_editor(
        &self,
        display: Option<Self::Display>,
        opened: Opened,
        command: impl Fn(&Self::Host<Editor>, EditorCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Self::Host<Editor>>;
    /// As `open_editor`; what is of the player stays with the shell.
    fn open_trim(
        &self,
        display: Option<Self::Display>,
        opened: Self::Recording,
        command: impl Fn(&Self::Host<Trim>, trim::Command) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Self::Host<Trim>>;

    fn change(&self) -> isize;
    /// Empties the clipboard for something still being made. `None`: the user is told.
    fn claim(&self) -> Option<Claim<Self>>;
    /// The count at which it holds.
    fn claimed(&self, claim: &Claim<Self>) -> Option<isize>;
    /// For what is there at `change`.
    fn claim_at(&self, change: isize) -> Claim<Self>;
    /// The count after it; `None`: something newer was there.
    fn copy_file(&self, claim: Claim<Self>, file: PathBuf) -> Result<Option<isize>, String>;
    /// As `copy_file`, for what was there at `change`.
    fn replace(&self, change: isize, clip: Clip) -> Result<Option<isize>, String>;
    /// Empties the clipboard if it is still at `change`, and gives the count after it.
    fn clear(&self, change: isize) -> Option<isize>;

    /// Selected in their folders, a window for each. Folders can be slow: not on this thread.
    fn reveal(&self, files: Vec<PathBuf>);
    fn show_general(&self);
    /// The dialog of the system, over the window `over`. Runs until the answer; `None`: canceled.
    /// `None` for `over`: the Library.
    fn ask_where(&self, over: Option<&Place<Self>>, wanted: &Wanted) -> Option<PathBuf>;
    fn cancel(&self);
    /// What the user asked for does not exist.
    fn nothing(&self, why: &str);
    fn remember(&self, tools: [ToolSettings; 2]);

    /// Out of sight until the Trash has answered: then `bring_back` or `close`.
    fn step_aside(&self, place: &Place<Self>) {
        place.leave();
    }

    /// Runs `dialog` now, or after the selection that would cover it.
    fn present(&self, dialog: impl FnOnce(&Captures<Self>) + Send + 'static);
    fn choose(&self, question: &Question) -> Answer;
    fn ask(&self, question: &Question) -> bool {
        self.choose(question) != Answer::Leave
    }

    fn account(&self, account: Account, note: String);
    fn show_account(&self);
    /// Where the address is entered; an upload waits for it.
    fn show_server(&self);
    /// Of a new link; `None`: the server decides.
    fn expiry_days(&self) -> Option<u16>;
    /// Whether a new screenshot is captured at its size in points.
    fn in_points(&self) -> bool {
        false
    }
    /// `None`: the built-in one.
    fn set_server(&self, server: Option<Server>) -> Result<(), String>;
    /// Of a check from the settings; `None`: it has begun.
    fn server_checked(&self, result: Option<Result<(), String>>);

    /// `None`: the user is told.
    fn open_library(
        &self,
        command: impl Fn(LibraryCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Self::Host<Library>>;
    /// `library::entries` with the dates of the system. On the thread of the writer.
    fn entries(history: &History, list: &List) -> Vec<Entry>;
    /// A local day, as `library::entries` takes it.
    fn day(at: u64) -> String;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Leave,
    Act,
    More,
}

/// Esc is `leave`.
pub struct Question {
    pub title: String,
    pub details: String,
    pub act: &'static str,
    /// A third button: it does more than `act`, and cannot be undone.
    pub more: Option<&'static str>,
    pub leave: &'static str,
    /// Return does not act.
    pub careful: bool,
}

/// What an update waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    Recording,
    Choosing,
    Typing,
    /// An upload, until there is a server and a sign-in.
    Connecting,
    Uploading,
    Saving,
}

impl Busy {
    /// In the menu.
    pub fn title(self) -> &'static str {
        match self {
            Self::Recording => "Stop Recording to Update",
            Self::Choosing => "Finish Capture to Update",
            Self::Typing => "Finish Settings to Update",
            Self::Connecting => "Connect to Update",
            Self::Uploading => "Uploading Before Update",
            Self::Saving => "Saving Before Update",
        }
    }

    pub fn sentence(self) -> &'static str {
        match self {
            Self::Recording => "A recording is in progress. Stop it first.",
            Self::Choosing => "A capture area is being selected. Finish or cancel it first.",
            Self::Typing => "Finish your unconfirmed changes in Settings first.",
            Self::Connecting => {
                "An upload is waiting for sign-in. Connect, or close Settings to cancel it."
            }
            Self::Uploading => "An upload is in progress. Wait for it to finish.",
            Self::Saving => "A capture is being saved. Wait for it to finish.",
        }
    }
}

/// What we put on the clipboard last.
struct Ours {
    /// The captures it is of.
    ids: Vec<u64>,
    /// The count after it, or of the claim while it is still being made.
    change: isize,
    /// The count once that is there.
    made: Change,
}

struct Asked<S: Shell> {
    output: Option<Output>,
    claim: Option<Claim<S>>,
    copied: Change,
    /// The count of the clipboard when an upload was asked for.
    receipt: Option<isize>,
    /// Of the sign-in then.
    live: Option<Live>,
    _promise: Option<Arc<()>>,
}

/// Open windows by item. One stays until the last answer to its `Command::Store`: an answer for an
/// item is always for the window found by it.
pub struct Windows<H>(RefCell<Vec<(u64, H)>>);

impl<H> Default for Windows<H> {
    fn default() -> Self {
        Self(RefCell::default())
    }
}

impl<H: Clone> Windows<H> {
    pub fn get(&self, id: u64) -> Option<H> {
        let open = self.0.borrow();
        let window = open.iter().find(|(item, _)| *item == id);
        window.map(|(_, host)| host.clone())
    }

    pub fn add(&self, id: u64, host: H) {
        self.0.borrow_mut().push((id, host));
    }

    pub fn forget(&self, id: u64) {
        self.0.borrow_mut().retain(|(item, _)| *item != id);
    }

    pub(crate) fn items(&self) -> Vec<u64> {
        self.0.borrow().iter().map(|(item, _)| *item).collect()
    }

    /// Whatever `act` does, the list is not borrowed.
    fn each(&self, act: impl Fn(&H)) {
        let open = self.0.borrow().clone();
        open.iter().for_each(|(_, host)| act(host));
    }
}

#[derive(Clone)]
pub enum Place<S: Shell> {
    Editor(S::Host<Editor>),
    Trim(S::Host<Trim>),
}

impl<S: Shell> Place<S> {
    pub(crate) fn leave(&self) {
        match self {
            Self::Editor(editor) => editor.leave(),
            Self::Trim(trim) => trim.leave(),
        }
    }

    fn may_delete(&self, may: bool) {
        match self {
            Self::Editor(editor) => editor.update(|editor| editor.may_delete(may)),
            Self::Trim(trim) => trim.update(|trim| trim.may_delete(may)),
        }
    }

    /// The capture stays after all.
    pub(crate) fn keep(&self, failed: Option<&'static str>) {
        match self {
            Self::Editor(editor) => editor.update(|editor| editor.stays(failed)),
            Self::Trim(trim) => trim.update(|trim| trim.stays(failed)),
        }
    }

    fn renamed(&self, renamed: Result<Item, &'static str>) {
        match self {
            Self::Editor(editor) => editor.update(|editor| editor.renamed(renamed)),
            Self::Trim(trim) => trim.update(|trim| trim.renamed(renamed)),
        }
    }

    pub(crate) fn bring_back(&self) {
        match self {
            Self::Editor(editor) => editor.bring_back(),
            Self::Trim(trim) => trim.bring_back(),
        }
    }

    pub(crate) fn close(&self) {
        match self {
            Self::Editor(editor) => editor.close(),
            Self::Trim(trim) => trim.close(),
        }
    }

    fn show(&self) {
        match self {
            Self::Editor(editor) => editor.show(),
            Self::Trim(trim) => trim.show(),
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        match self {
            Self::Editor(editor) => editor.is_open(),
            Self::Trim(trim) => trim.is_open(),
        }
    }

    pub(crate) fn tell(&self, status: Status) {
        match self {
            Self::Editor(editor) => editor.update(|editor| editor.tell(status)),
            Self::Trim(trim) => trim.update(|trim| trim.tell(status)),
        }
    }
}

/// Of one press, each with the file of its revision, which stays until it is written.
type Files = Vec<(Revision, PathBuf, Hold)>;

/// The window a Save As… was pressed in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asker {
    Library,
    /// Or the capture itself, which has just got it.
    Capture,
}

pub struct Captures<S: Shell> {
    pub shell: S,
    pub writer: Sender<Order<S>>,
    pub editors: Windows<S::Host<Editor>>,
    /// The item whose window opened by itself last.
    untouched: Cell<Option<u64>>,
    /// Items in the window that opened by itself, not closed since.
    fresh: RefCell<HashSet<u64>>,
    pub trimmers: Windows<S::Host<Trim>>,
    /// Until its file is in the history.
    pub recording: RefCell<recorder::Flow<S>>,
    pub exports: Exports,
    /// Each waits for the answers of the exports it has stopped: Windows moves no folder whose files
    /// are open.
    pub(crate) deletions: RefCell<Vec<(Vec<u64>, Order<S>)>>,
    ours: RefCell<Option<Ours>>,
    /// Ends the reading of the file the Library shows large.
    pub(crate) look: RefCell<Arc<AtomicBool>>,
    /// The last chosen area, never a whole display.
    pub previous: Cell<Option<(S::Display, PixelRect)>>,
    pub(crate) uploads: RefCell<Flow<S>>,
    /// Shared by what the writer answers with an upload: until then the server stays.
    promise: Arc<()>,
    pub(crate) sync: RefCell<Sync>,
    pub(crate) library: RefCell<Option<S::Host<Library>>>,
    /// That the Library was read on: it says Today.
    pub(crate) day: RefCell<String>,
    /// Shared by every Save As… from its press to its end, but not while the person is asked where:
    /// the captures are in the Library, and quitting loses nothing.
    saves: Arc<()>,
    /// Of the one that writes.
    turn: Arc<Mutex<()>>,
    /// To be asked about, one after the other.
    unplaced: RefCell<VecDeque<(Files, Asker)>>,
    placing: Cell<bool>,
    /// Recordings that ended under that dialog: their windows would lie behind it.
    late: RefCell<Vec<(u64, writer::Film<S>)>>,
    /// Items in a Save As…, once for each, until it is written or canceled.
    exporting: RefCell<Vec<u64>>,
}

impl<S: Shell> Captures<S> {
    pub fn new(shell: S, writer: Sender<Order<S>>, server: &Choice, ways: Arc<Ways>) -> Self {
        let heard = |event| S::with(|captures| captures.heard(event));
        let sync = Sync::new(ways.folder());
        let uploads = Flow::new(shell.clone(), writer.clone(), server, ways, heard);
        let captures = Self::with_uploads(shell, writer, uploads);
        captures.sync.replace(sync);
        captures.load_cloud();
        captures
    }

    fn with_uploads(shell: S, writer: Sender<Order<S>>, uploads: Flow<S>) -> Self {
        Self {
            recording: RefCell::new(recorder::Flow::new(shell.clone())),
            shell,
            writer,
            editors: Windows::default(),
            untouched: Cell::default(),
            fresh: RefCell::default(),
            trimmers: Windows::default(),
            exports: Exports::default(),
            deletions: RefCell::default(),
            ours: RefCell::default(),
            look: RefCell::default(),
            previous: Cell::default(),
            uploads: RefCell::new(uploads),
            promise: Arc::default(),
            sync: RefCell::default(),
            library: RefCell::default(),
            day: RefCell::default(),
            saves: Arc::default(),
            turn: Arc::default(),
            unplaced: RefCell::default(),
            placing: Cell::default(),
            late: RefCell::default(),
            exporting: RefCell::default(),
        }
    }

    pub fn send(&self, order: Order<S>) {
        if self.writer.send(order).is_err() {
            self.shell.fail(
                "Could not save the capture.",
                concat!("Restart ", env!("APP_NAME"), ".").into(),
            );
        }
    }

    pub fn keep(
        &self,
        display: S::Display,
        frame: Image,
        scale: f64,
        area: PixelRect,
        drawn: Drawn,
        output: Output,
    ) {
        self.shell.cancel();
        // The monitor may have shrunk since the area was chosen.
        let area = area.within(frame.size);
        if area.width == 0 || area.height == 0 {
            return self.shell.nothing("The area is outside the display.");
        }
        if area != whole(frame.size) {
            self.previous.set(Some((display, area)));
        }
        let claims = output.copies() || output == Output::Upload;
        let claim = claims.then(|| self.shell.claim()).flatten();
        self.write_capture(display, frame, (scale, area), drawn, output, claim);
    }

    pub fn keep_window(
        &self,
        display: S::Display,
        frame: Image,
        scale: f64,
        mut area: PixelRect,
        output: Output,
        claim: Claim<S>,
    ) {
        if self.shell.in_points() {
            // Around its shadow nothing is painted. Lines stay on whole points of the window.
            area = area.by(scale as u32).within(frame.size);
        }
        self.write_capture(
            display,
            frame,
            (scale, area),
            Drawn::default(),
            output,
            Some(claim),
        );
    }

    fn write_capture(
        &self,
        display: S::Display,
        frame: Image,
        (scale, area): (f64, PixelRect),
        Drawn {
            mut document,
            tool,
            sized,
        }: Drawn,
        output: Output,
        mut claim: Option<Claim<S>>,
    ) {
        self.compare_links();
        let copy = claim.take_if(|_| output != Output::CopyFile);
        let points = if self.shell.in_points() {
            in_points(area.size(), scale)
        } else {
            None
        };
        if let Some(points) = points
            && !sized
        {
            document.output_size = Some(points);
        }
        let display = self.shell.display().unwrap_or(display);
        let promise = self.promise_for(Some(output));
        let live = self.uploads.borrow().live();
        self.send(Order::Capture(Capture {
            frame,
            area,
            scale,
            points,
            document,
            copy,
            hand_out: output.hands_out(),
            stored: Box::new(move |opened, file, change| {
                let _promise = promise;
                S::with(|captures| {
                    let revision = Revision::from(&opened.item);
                    captures.put(vec![revision.item], change);
                    let copied = change.is_some() || output == Output::CopyFile;
                    if let Some(editor) = captures.show(display, opened) {
                        if let Some(text) = captures.shell.text() {
                            editor.update(|editor| editor.go_on_with(tool, &*text));
                        }
                        if copied {
                            editor.update(Editor::opened_copied);
                        }
                    }
                    captures.deliver(Some(output), revision, claim, change, file, live);
                    changed(&captures.shell);
                });
            }),
        }));
    }

    pub fn recorded(&self, item: Item, file: HandedOut, shown: Option<writer::Film<S>>) {
        let revision = Revision::from(&item);
        let claim = self.recording.borrow_mut().claim();
        if let Some(film) = shown {
            if self.placing.get() {
                self.late.borrow_mut().push((revision.item, film));
            } else {
                self.show_film(revision.item, film);
            }
        }
        self.deliver(Some(Output::CopyFile), revision, claim, None, file, None);
    }

    fn show_film(&self, id: u64, (recording, picture): writer::Film<S>) {
        if let Some(display) = self.shell.display()
            && let Some(window) = self.show_recording(display, id, recording)
        {
            window.update(|trim| picture.map_or_else(Vec::new, |first| trim.picture(first)));
        }
    }

    /// What follows once `revision` is in the history. The writer has copied an image already;
    /// `claim` is for `file`. An upload replaces what is on the clipboard at `change`, and is for
    /// the sign-in of `live`.
    pub fn deliver(
        &self,
        output: Option<Output>,
        revision: Revision,
        claim: Option<Claim<S>>,
        mut change: Option<isize>,
        file: HandedOut,
        live: Option<Live>,
    ) {
        self.refresh_library();
        if let Some((claim, (file, _))) = claim.zip(file.clone()) {
            change = self.shell.copy_file(claim, file).unwrap_or_else(|why| {
                self.copy_refused(why);
                None
            });
            self.put(vec![revision.item], change);
            self.compare_links();
        }
        match (output, file) {
            (Some(Output::Upload), file) => self.upload(revision, change, true, file, live),
            (Some(Output::Save), Some((file, hold))) => {
                self.save(vec![(revision, file, hold)], Asker::Capture);
            }
            _ => {}
        }
    }

    /// Asks where, or after what covers the dialog. Each file is of its revision, whatever was stored
    /// since.
    pub(crate) fn save(&self, files: Files, from: Asker) {
        let ids = files.iter().map(|(revision, ..)| revision.item);
        self.exporting.borrow_mut().extend(ids);
        self.show_exporting(&files);
        self.unplaced.borrow_mut().push_back((files, from));
        // Not inside the answer to the press: that would last as long as the dialog.
        self.shell
            .post(|| S::with(|captures| captures.shell.present(Self::place_next)));
    }

    fn exported(&self, files: &Files) {
        for (revision, ..) in files {
            let mut all = self.exporting.borrow_mut();
            if let Some(at) = all.iter().position(|id| *id == revision.item) {
                all.swap_remove(at);
            }
        }
        self.show_exporting(files);
    }

    fn show_exporting(&self, files: &Files) {
        for (revision, ..) in files {
            if let Some(place) = self.place(revision.item) {
                place.may_delete(!self.is_exporting(revision.item));
            }
        }
    }

    pub(crate) fn is_exporting(&self, id: u64) -> bool {
        self.exporting.borrow().contains(&id)
    }

    /// Whether the dialog of Save As… is open.
    pub fn is_placing(&self) -> bool {
        self.placing.get()
    }

    fn place_next(&self) {
        // The one that is open comes back for the rest.
        if self.placing.get() {
            return;
        }
        let next = self.unplaced.borrow_mut().pop_front();
        let Some((files, from)) = next else {
            for (id, film) in self.late.take() {
                if self.place(id).is_none() {
                    self.show_film(id, film);
                }
            }
            return;
        };
        self.placing.set(true);
        changed(&self.shell);
        let target = self.ask_where(&files, from);
        self.placing.set(false);
        if let Some(target) = target {
            self.write_files(files, target);
        } else {
            self.exported(&files);
        }
        changed(&self.shell);
        self.shell.present(Self::place_next);
    }

    fn ask_where(&self, files: &Files, from: Asker) -> Option<Target> {
        let [(revision, file, _)] = &files[..] else {
            let folder = self.shell.ask_where(None, &Wanted::Folder(files.len()));
            return folder.map(Target::Folder);
        };
        let place = self.place(revision.item);
        let place = place.filter(|place| from == Asker::Capture && place.is_open());
        if let Some(place) = &place {
            place.show();
        }
        let path = self.shell.ask_where(place.as_ref(), &Wanted::File(file))?;
        Some(Target::file(path, file))
    }

    fn write_files(&self, files: Files, target: Target) {
        // Onto another disk it takes a while.
        if let [(revision, ..)] = &files[..]
            && let Some(place @ Place::Trim(_)) = self.place(revision.item)
        {
            place.tell(Status::Said("Saving…"));
        }
        let (system, saves, turn) = (self.shell.clone(), self.saves.clone(), self.turn.clone());
        self.exports.run(move || {
            let turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
            let mut done = Vec::new();
            for (revision, file, _) in &files {
                let result = saved::save(file, revision.output, &target);
                let failed = result.is_err();
                done.push(result.map_err(|error| saved::why_not(&error)));
                // The others would fail as well, each after its timeout.
                if failed {
                    break;
                }
            }
            drop(turn);
            system.post(move || {
                S::with(|captures| {
                    match &files[..] {
                        [(revision, ..)] => captures.saved(*revision, done.remove(0)),
                        all => captures.saved_several(all.len(), done),
                    }
                    drop(saves);
                    captures.exported(&files);
                    changed(&captures.shell);
                });
            });
        });
    }

    fn saved_several(&self, count: usize, done: Vec<Result<PathBuf, &'static str>>) {
        let written = done.iter().filter(|one| one.is_ok()).count();
        for _ in 0..written {
            self.tell_library(Done::Saved);
        }
        if let Some(Err(why)) = done.last() {
            let left = count - written;
            let details =
                format!("{left} of {count} copies are missing. The captures are in the Library.");
            self.shell.fail(why, details);
        }
    }

    /// In the folders of the person, else one of the Library.
    pub(crate) fn show_files(&self, ids: Vec<u64>) {
        self.look_up(
            move |history| {
                let shown = |item: &&Item| {
                    ids.contains(&item.meta.created_at) && item.meta.rev == item.meta.output_rev
                };
                Ok(history.items().iter().filter(shown).cloned().collect())
            },
            |captures, items: io::Result<Vec<Item>>| {
                let system = captures.shell.clone();
                let items = items.unwrap_or_default();
                captures.exports.run(move || {
                    let mut files: Vec<_> = items.iter().filter_map(saved::current).collect();
                    if files.is_empty() {
                        // Each lies in a folder of its own: all of them would be as many windows.
                        files.extend(items.iter().find_map(|item| item.snapshot().ok()));
                    }
                    if !files.is_empty() {
                        system.post(move || S::with(|captures| captures.shell.reveal(files)));
                    }
                });
            },
        );
    }

    /// The answer to Save.
    pub(crate) fn saved(&self, revision: Revision, result: Result<PathBuf, &'static str>) {
        let why = result.as_ref().err().copied();
        if self.say_saved(revision, result) {
            return;
        }
        match why {
            Some(why) => self
                .shell
                .fail(why, "The capture is in the Library.".into()),
            None => self.tell_library(Done::Saved),
        }
    }

    /// `false`: there is no window for it.
    fn say_saved(&self, revision: Revision, result: Result<PathBuf, &'static str>) -> bool {
        let place = self.place(revision.item).filter(Place::is_open);
        let text = self.shell.text();
        place.zip(text).is_some_and(|(place, text)| match place {
            Place::Editor(editor) => {
                let mut told = false;
                editor.update(|editor| {
                    let (said, out) = editor.saved(result, &*text);
                    told = said;
                    out
                });
                told
            }
            Place::Trim(trim) => {
                let mut told = false;
                trim.update(|trim| {
                    let (said, out) = trim.saved(result, &*text);
                    told = said;
                    out
                });
                told
            }
        })
    }

    fn closed(&self, id: u64) {
        self.fresh.borrow_mut().remove(&id);
        self.editors.forget(id);
        self.trimmers.forget(id);
        self.show_open();
    }

    /// Before the answer to the order that wanted the copy.
    pub fn copy_refused(&self, why: String) {
        // A window that closes after copying stays.
        self.editors.each(|editor| editor.update(Editor::stay));
        self.trimmers.each(|trim| trim.update(Trim::stay));
        self.shell.fail("Could not copy the capture.", why);
    }

    pub(crate) fn place(&self, id: u64) -> Option<Place<S>> {
        if let Some(editor) = self.editors.get(id) {
            return Some(Place::Editor(editor));
        }
        self.trimmers.get(id).map(Place::Trim)
    }

    pub(crate) fn show(&self, display: S::Display, opened: Opened) -> Option<S::Host<Editor>> {
        let id = opened.item.meta.created_at;
        self.dismiss();
        let editor = self.edit(Some(display), opened)?;
        self.untouched.set(Some(id));
        self.fresh.borrow_mut().insert(id);
        Some(editor)
    }

    pub(crate) fn show_recording(
        &self,
        display: S::Display,
        id: u64,
        opened: S::Recording,
    ) -> Option<S::Host<Trim>> {
        self.dismiss();
        let trim = self.play(Some(display), id, opened)?;
        self.untouched.set(Some(id));
        self.fresh.borrow_mut().insert(id);
        Some(trim)
    }

    fn play(
        &self,
        display: Option<S::Display>,
        id: u64,
        opened: S::Recording,
    ) -> Option<S::Host<Trim>> {
        let trim = self.shell.open_trim(
            display,
            opened,
            move |host, asked| S::with(|captures| captures.trimmed(host, id, asked)),
            move || S::with(|captures| captures.closed(id)),
        )?;
        self.trimmers.add(id, trim.clone());
        self.show_open();
        Place::<S>::Trim(trim.clone()).may_delete(!self.is_exporting(id));
        Some(trim)
    }

    fn dismiss(&self) {
        let Some(id) = self.untouched.take() else {
            return;
        };
        if self.uploads.borrow().uploading(id) {
            return;
        }
        if let Some(editor) = self.editors.get(id) {
            let mut untouched = false;
            editor.update(|editor| {
                untouched = editor.is_untouched();
                Vec::new()
            });
            if untouched {
                editor.close();
            }
        }
        if let Some(trim) = self.trimmers.get(id) {
            let mut untouched = false;
            trim.update(|trim| {
                untouched = trim.is_untouched();
                Vec::new()
            });
            if untouched {
                trim.close();
            }
        }
    }

    /// `None`: the latest item.
    pub fn open_editor(&self, id: Option<u64>) {
        self.shell.cancel();
        let mut open = self.editors.items();
        open.extend(self.trimmers.items());
        self.send(Order::Open {
            id,
            open,
            found: Box::new(|found| S::with(|captures| captures.found(found))),
        });
    }

    fn found(&self, found: Found<S>) {
        let id = match &found {
            Found::Nothing => return self.shell.nothing("No captures yet."),
            Found::Open(id) | Found::Recording(id, _) => *id,
            Found::Closed(opened) => opened.item.meta.created_at,
        };
        // Asked for: its window is not in the way of the next capture.
        if self.untouched.get() == Some(id) {
            self.untouched.take();
        }
        if let Some(open) = self.editors.get(id) {
            return open.show();
        }
        if let Some(open) = self.trimmers.get(id) {
            return open.show();
        }
        let opened = match found {
            Found::Closed(opened) => opened,
            Found::Recording(_, opened) => {
                self.play(None, id, opened);
                return;
            }
            // Closed since the request.
            _ => return self.open_editor(Some(id)),
        };
        self.edit(None, *opened);
    }

    fn edit(&self, display: Option<S::Display>, opened: Opened) -> Option<S::Host<Editor>> {
        let id = opened.item.meta.created_at;
        let (original, scale) = (opened.original.clone(), opened.scale);
        let hold = opened.hold.clone();
        let editor = self.shell.open_editor(
            display,
            opened,
            move |host, asked| {
                // The window owns this closure, and with it the hold.
                let _held: &Hold = &hold;
                S::with(|captures| captures.edited(host, id, &original, scale, asked));
            },
            move || S::with(|captures| captures.closed(id)),
        )?;
        self.editors.add(id, editor.clone());
        self.show_open();
        Place::<S>::Editor(editor.clone()).may_delete(!self.is_exporting(id));
        Some(editor)
    }

    fn edited(
        &self,
        host: &S::Host<Editor>,
        id: u64,
        original: &Image,
        scale: f64,
        asked: EditorCommand,
    ) {
        match asked {
            EditorCommand::Store {
                document,
                output,
                label,
            } => {
                let mut asked = self.asked(id, output);
                let copy = asked.claim.take_if(|_| output == Some(Output::Copy));
                self.send(Order::Edit(Edit {
                    id,
                    original: original.clone(),
                    scale,
                    document,
                    copy,
                    copied: asked.copied.clone(),
                    hand_out: output.is_some_and(Output::hands_out).then_some(label),
                    stored: Box::new(move |stored| {
                        S::with(|captures| {
                            captures.stored(id, asked, stored);
                        });
                    }),
                }));
            }
            EditorCommand::Edited => {
                let cancelled = self.uploads.borrow_mut().edited(id);
                if cancelled {
                    host.update(|editor| editor.tell(UPLOAD_CANCELLED));
                    self.report();
                }
            }
            EditorCommand::Remember(tools) => self.shell.remember(tools),
            EditorCommand::Reconnect(change) => {
                let mut revision = None;
                host.update(|editor| {
                    revision = Some(editor.revision());
                    Vec::new()
                });
                if let Some(revision) = revision {
                    let live = self.uploads.borrow().live();
                    self.upload(revision, change, false, None, live);
                }
            }
            EditorCommand::Drag(_) | EditorCommand::Fit(_) => {}
            EditorCommand::Hide(true) => host.hide(),
            EditorCommand::Hide(false) => host.bring_back(),
            EditorCommand::Leave => host.leave(),
            EditorCommand::Open(url) => self.open_link(&url),
            EditorCommand::CopyLink(revision, link) => self.copy_link(revision, link),
            EditorCommand::CheckLink => self.compare_links(),
            EditorCommand::Reveal(file) => self.shell.reveal(vec![file]),
            EditorCommand::Rename(label) => self.rename(id, label),
            EditorCommand::Library => self.open_library(),
            EditorCommand::Delete => self.delete_here(id, self.fresh.borrow().contains(&id)),
        }
    }

    /// `ids` are on the clipboard, since `change`.
    pub(crate) fn put(&self, ids: Vec<u64>, change: Option<isize>) {
        if let Some(change) = change {
            self.put_later(ids, change, Change::default());
        }
    }

    /// `change`: of the claim. `made` gets the count of the copy.
    pub(crate) fn put_later(&self, ids: Vec<u64>, change: isize, made: Change) {
        // The answer to an older copy can come after a newer claim.
        if self.shell.change() == change {
            self.ours.replace(Some(Ours { ids, change, made }));
        }
    }

    /// `ids` are deleted: what we copied of them alone goes, also when it is still being made.
    pub(crate) fn take_back(&self, ids: &[u64]) {
        // Not borrowed below: a refusal is told, and other events can run meanwhile.
        let change = self.ours.borrow().as_ref().and_then(|ours| {
            let all = ours.ids.iter().all(|id| ids.contains(id));
            all.then(|| ours.made.get().copied().unwrap_or(ours.change))
        });
        if let Some(change) = change
            && self.shell.clear(change).is_some()
        {
            self.compare_links();
        }
    }

    /// After every write to the clipboard: only the window with the link on it may say «Copied».
    pub(crate) fn compare_links(&self) {
        let change = self.shell.change();
        self.editors
            .each(|editor| editor.update(|editor| editor.compare_clipboard(change)));
        self.trimmers
            .each(|trim| trim.update(|trim| trim.compare_clipboard(change)));
    }

    pub(crate) fn open_link(&self, url: &str) {
        if !service::is_web(url) || !self.shell.open_browser(url) {
            let why = "The link is still in the window.".into();
            self.shell.fail("Could not open your browser.", why);
        }
    }

    fn trimmed(&self, host: &S::Host<Trim>, id: u64, asked: trim::Command) {
        match asked {
            trim::Command::Edited => {
                if self.uploads.borrow_mut().edited(id) {
                    host.update(|trim| trim.tell(UPLOAD_CANCELLED));
                    self.report();
                }
            }
            trim::Command::Pressed(output, press) => press.give(self.asked(id, Some(output))),
            trim::Command::Reconnect(change) => {
                let mut revision = None;
                host.update(|trim| {
                    revision = Some(trim.revision());
                    Vec::new()
                });
                if let Some(revision) = revision {
                    let live = self.uploads.borrow().live();
                    self.upload(revision, change, false, None, live);
                }
            }
            trim::Command::Hide(true) => host.hide(),
            trim::Command::Hide(false) => host.bring_back(),
            trim::Command::Leave => host.leave(),
            trim::Command::Open(url) => self.open_link(&url),
            trim::Command::CopyLink(revision, link) => self.copy_link(revision, link),
            trim::Command::CheckLink => self.compare_links(),
            trim::Command::Reveal(file) => self.shell.reveal(vec![file]),
            trim::Command::Rename(label) => self.rename(id, label),
            trim::Command::Library => self.open_library(),
            trim::Command::Delete => self.delete_here(id, self.fresh.borrow().contains(&id)),
            _ => {}
        }
    }

    fn rename(&self, id: u64, label: Label) {
        let stored: Stored = Box::new(move |renamed| {
            S::with(|captures| {
                let renamed = renamed.map(|(item, _)| item);
                match (captures.place(id), renamed) {
                    (Some(place), renamed) => place.renamed(renamed),
                    (None, Err(why)) => {
                        let details = "The capture keeps its old name.".into();
                        captures.shell.fail(why, details);
                    }
                    (None, Ok(_)) => {}
                }
            });
        });
        self.send(Order::Rename { id, label, stored });
    }

    /// A save of the cut of `id`; `write` takes what follows its answer.
    pub fn trim(&self, id: u64, store: &trim::Store, write: impl FnOnce(Stored)) {
        let asked = store.press.take();
        let asked = asked.unwrap_or_else(|| self.asked(id, store.output));
        changed(&self.shell);
        write(Box::new(move |stored| {
            S::with(|captures| captures.stored(id, asked, stored));
        }));
    }

    fn promise_for(&self, output: Option<Output>) -> Option<Arc<()>> {
        match output {
            Some(Output::Upload) => Some(self.promise()),
            Some(Output::Save) => {
                changed(&self.shell);
                Some(self.saves.clone())
            }
            _ => None,
        }
    }

    pub(crate) fn saving(&self) -> bool {
        Arc::strong_count(&self.saves) > 1
    }

    /// Held until the upload asked for is in the queue.
    pub(crate) fn promise(&self) -> Arc<()> {
        changed(&self.shell);
        self.promise.clone()
    }

    pub(crate) fn uploading(&self) -> bool {
        Arc::strong_count(&self.promise) > 1 || self.uploads.borrow().has_work()
    }

    fn asked(&self, id: u64, output: Option<Output>) -> Asked<S> {
        let receipt = (output == Some(Output::Upload)).then(|| self.shell.change());
        let claim = output.filter(|output| output.copies());
        let claim = claim.and_then(|_| self.shell.claim());
        let copied = Change::default();
        if let Some(change) = claim.as_ref().and_then(|claim| self.shell.claimed(claim)) {
            self.put_later(vec![id], change, copied.clone());
        }
        Asked {
            output,
            claim,
            copied,
            receipt,
            live: self.uploads.borrow().live(),
            _promise: self.promise_for(output),
        }
    }

    fn stored(&self, id: u64, asked: Asked<S>, stored: Result<(Item, Handed), &'static str>) {
        if let Some(trim) = self.trimmers.get(id) {
            let holds = |claim| {
                let at = self.shell.claimed(claim);
                at.is_none_or(|at| at == self.shell.change())
            };
            let holds = asked.claim.as_ref().is_some_and(holds);
            let cut = stored.clone().map(|(item, file)| {
                let copied = file.map(|file| holds && file.is_some());
                (item, copied)
            });
            trim.update(|trim| trim.stored(cut));
        }
        let (item, file) = match stored {
            Ok((item, Ok(file))) => (Ok(item), file),
            Ok((_, Err(why))) | Err(why) => (Err(why), None),
        };
        let revision = item.as_ref().ok().map(Revision::from);
        if let Some(editor) = self.editors.get(id) {
            editor.update(|editor| editor.stored(item));
        }
        // Its copy began with a claim. After the answer: the window that copied drops its strip.
        self.compare_links();
        let mut deleted = false;
        let ready = |(exports, _): &mut (Vec<u64>, _)| {
            deleted |= exports.contains(&id);
            exports.retain(|export| *export != id);
            exports.is_empty()
        };
        // Not borrowed below: a refusal is told, and other events can run meanwhile.
        let ready: Vec<_> = self.deletions.borrow_mut().extract_if(.., ready).collect();
        for (_, order) in ready {
            self.send(order);
        }
        if let Some(revision) = revision {
            // None was handed out if the name it was asked for with was not stored.
            let output = asked.output.filter(|_| file.is_some() && !deleted);
            self.deliver(
                output,
                revision,
                asked.claim,
                asked.receipt,
                file,
                asked.live,
            );
        }
        changed(&self.shell);
    }

    pub fn retain(&self, days: u16) {
        if self.writer.send(Order::Retention(days)).is_ok() {
            self.refresh_library();
        } else {
            self.shell.fail(
                "Could not update the retention setting.",
                concat!("Restart ", env!("APP_NAME"), " to apply the setting.").into(),
            );
        }
    }

    pub fn rebind(&self, keys: &Rc<Keymap>) {
        self.editors
            .each(|editor| editor.update(|editor| editor.rebind(keys.clone())));
        self.trimmers.each(|trim| {
            trim.update(|trim| {
                trim.rebind(keys.clone());
                Vec::new()
            });
        });
        if let Some(library) = self.library() {
            library.update(|library| library.rebind(keys.clone()));
        }
    }

    /// Before the process ends: `false` when edits or captures would be lost, and the user is told.
    pub fn saved_all(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let text = self.shell.text();
        if let Some(text) = &text {
            self.editors
                .each(|editor| editor.update(|editor| editor.save(&**text)));
        }
        self.trimmers.each(|trim| trim.update(Trim::save));
        let left = || deadline.saturating_duration_since(Instant::now());
        self.recording.borrow_mut().stop();
        let finished = self.recording.borrow().wait(left()) && self.exports.wait(left());
        let written = finished.then(|| drain(&self.writer, left()));
        // Ordered by the answer to another one, which only this thread can give.
        let trims = self.trimmers.items();
        let queued = trims
            .iter()
            .any(|id| self.of_trim(*id, Trim::is_queued) == Some(true))
            || !self.deletions.borrow().is_empty();
        match written.flatten() {
            Some(true) if queued => self.still_saving(),
            Some(true) if text.is_some() => return true,
            None => self.still_saving(),
            Some(_) => self.shell.fail(
                concat!(env!("APP_NAME"), " did not quit."),
                "Something could not be saved.".into(),
            ),
        }
        false
    }

    /// What was asked for at the very end is written. `false`: not in time.
    pub fn settled(&self, limit: Duration) -> bool {
        self.exports.wait(limit) && drain(&self.writer, limit).is_some()
    }

    /// What an update waits for. `choosing`: an area. `typing`: in Settings.
    pub fn busy(&self, choosing: bool, typing: bool) -> Option<Busy> {
        let recording = self.recording.borrow();
        let trimming = self.trimmers.items().iter().any(|id| self.trimming(*id));
        Some(match () {
            () if recording.running().is_some() => Busy::Recording,
            () if choosing => Busy::Choosing,
            () if typing => Busy::Typing,
            () if self.uploads.borrow().waits() => Busy::Connecting,
            () if self.uploading() => Busy::Uploading,
            () if trimming
                || self.saving()
                || self.placing.get()
                || recording.is_active()
                || !self.exports.wait(Duration::ZERO) =>
            {
                Busy::Saving
            }
            () => return None,
        })
    }

    pub(crate) fn trimming(&self, id: u64) -> bool {
        self.of_trim(id, Trim::saving) == Some(true)
    }

    pub(crate) fn of_trim<T>(&self, id: u64, what: fn(&Trim) -> T) -> Option<T> {
        let mut answer = None;
        self.trimmers.get(id)?.update(|trim| {
            answer = Some(what(trim));
            Vec::new()
        });
        answer
    }

    pub fn still_saving(&self) {
        self.shell.fail(
            concat!(env!("APP_NAME"), " is still saving."),
            "Quit again in a moment.".into(),
        );
    }

    pub fn close_all(&self) {
        self.editors.each(Window::close);
        self.trimmers.each(Window::close);
        if let Some(library) = self.library() {
            library.close();
        }
    }
}
