use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use glib::MainLoop;
use papershot_core::canvas::TextMeasure;
use papershot_core::captures::{Answer, Captures, Place, Question, Shell};
use papershot_core::cloud::List;
use papershot_core::editor::trim::{Command as TrimCommand, Stop, Store, Trim};
use papershot_core::editor::{Command as EditorCommand, Editor};
use papershot_core::history::History;
use papershot_core::history::writer::Opened;
use papershot_core::history::writer::Shell as _;
use papershot_core::library::{Command as LibraryCommand, Entry, Library};
use papershot_core::saved::Wanted;
use papershot_core::settings::Shell as _;
use papershot_core::settings::window::{Account, Command, Window as Settings};
use papershot_core::surface::{Clip, Effect, Surface};
use papershot_core::tools::ToolSettings;
use papershot_core::upload::server::Server;

use super::{App, with};
use crate::exchange::{self, Claim};
use crate::host::{self, Display, Host, Monitor};
use crate::writer::System;
use crate::{bus, dialog, editor, library, media, save_dialog, trim};

impl Shell for System {
    type Host<T: Surface + 'static> = Host<T>;
    type Display = Display;

    fn with(act: impl FnOnce(&Captures<Self>)) {
        with(|app| act(&app.captures));
    }

    fn text(&self) -> Option<Rc<dyn TextMeasure>> {
        Some(host::shared_drawing().ok()?)
    }

    fn display(&self) -> Option<Display> {
        Some(host::current_monitor().ok()?.display)
    }

    fn open_editor(
        &self,
        display: Option<Display>,
        opened: Opened,
        command: impl Fn(&Host<Editor>, EditorCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Editor>> {
        let mut window = None;
        with(|app| {
            let (keys, tools) = (app.settings.keymap(), app.settings.tools());
            let quiet = display.is_some() && app.is_quiet();
            let open = |monitor| editor::open(monitor, quiet, opened, keys, tools, command, closed);
            let opened = monitor(display).and_then(open);
            window = app.told("Could not open the Editor.", opened);
        });
        window
    }

    fn open_trim(
        &self,
        display: Option<Display>,
        opened: trim::Opened,
        command: impl Fn(&Host<Trim>, TrimCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Trim>> {
        let mut window = None;
        with(|app| {
            let store = |recording: &trim::Opened, store| {
                with(|app| app.store_trim(recording, store));
            };
            let keys = app.settings.keymap();
            let quiet = display.is_some() && app.is_quiet();
            let open = |at| trim::open(at, quiet, opened, keys, store, command, closed);
            let opened = monitor(display).and_then(open);
            window = app.told("Could not open the recording.", opened);
        });
        window
    }

    fn change(&self) -> isize {
        exchange::change()
    }

    fn claim(&self) -> Option<Claim> {
        Claim::new()
            .inspect_err(|error| with(|app| app.captures.copy_refused(error.to_string())))
            .ok()
    }

    fn claimed(&self, claim: &Claim) -> Option<isize> {
        claim.change
    }

    fn claim_at(&self, change: isize) -> Claim {
        Claim {
            change: Some(change),
        }
    }

    fn copy_file(&self, claim: Claim, file: PathBuf) -> Result<Option<isize>, String> {
        claim.files(&[file]).map_err(|error| error.to_string())
    }

    fn replace(&self, change: isize, clip: Clip) -> Result<Option<isize>, String> {
        exchange::replace(change, clip).map_err(|error| error.to_string())
    }

    fn clear(&self, change: isize) -> Option<isize> {
        let cleared = exchange::clear(change);
        let cleared = cleared.inspect_err(|_| {
            let what = "The old copy is still on the clipboard.";
            let why = "Another application uses the clipboard.";
            with(|app| app.fail(what, why));
        });
        cleared.ok()?
    }

    fn reveal(&self, files: Vec<PathBuf>) {
        thread::spawn(move || {
            if let Err(error) = bus::show_files(&files) {
                System.fail("Could not show the file.", error.to_string());
            }
        });
    }

    fn ask_where(&self, over: Option<&Place<Self>>, wanted: &Wanted) -> Option<PathBuf> {
        let mut chosen = None;
        with(|app| {
            let over = match over {
                Some(Place::Editor(editor)) => editor.window(),
                Some(Place::Trim(trim)) => trim.window(),
                None => app.captures.library().and_then(|library| library.window()),
            };
            if app.asking.replace(true) {
                return;
            }
            let waits = MainLoop::new(None, false);
            app.dialog.replace(Some(waits.clone()));
            let answer = save_dialog::ask(over, wanted, &waits);
            app.dialog.take();
            app.asking.set(false);
            if app.quits.take() {
                System.post(|| with(App::quit));
            }
            app.present_waiting();
            chosen = app.told("Could not open Save As.", answer).flatten();
        });
        chosen
    }

    fn show_general(&self) {
        show_settings(Settings::open_general);
    }

    fn cancel(&self) {
        with(App::cancel);
    }

    fn nothing(&self, why: &str) {
        with(|app| app.notify(why));
    }

    fn remember(&self, tools: [ToolSettings; 2]) {
        with(|app| app.settings.remember(&tools));
    }

    fn present(&self, dialog: impl FnOnce(&Captures<Self>) + Send + 'static) {
        with(|app| app.present(Box::new(dialog)));
    }

    fn choose(&self, question: &Question) -> Answer {
        let mut answer = Answer::Leave;
        with(|app| answer = app.choose(question));
        answer
    }

    fn account(&self, account: Account, note: String) {
        with(|app| app.settings.set_account(account, note));
    }

    fn show_account(&self) {
        show_settings(Settings::open_account);
    }

    fn show_server(&self) {
        show_settings(Settings::open_server);
    }

    fn expiry_days(&self) -> Option<u16> {
        let mut days = None;
        with(|app| days = app.settings.upload_expiry_days());
        days
    }

    fn set_server(&self, server: Option<Server>) -> Result<(), String> {
        let mut result = Ok(());
        with(|app| result = app.settings.set_server(server));
        result
    }

    fn server_checked(&self, result: Option<Result<(), String>>) {
        with(|app| app.settings.server_checked(result));
    }

    fn open_library(
        &self,
        command: impl Fn(LibraryCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Library>> {
        let mut window = None;
        with(|app| {
            let keys = app.settings.keymap();
            let open = |monitor| library::open(monitor, keys, command, closed);
            let opened = monitor(None).and_then(open);
            window = app.told("Could not open the Library.", opened);
        });
        window
    }

    fn entries(history: &History, list: &List) -> Vec<Entry> {
        library::entries(history, list)
    }
    fn day(at: u64) -> String {
        library::day(at)
    }
}

/// `display`, while it is there, else the one in use.
fn monitor(display: Option<Display>) -> io::Result<Monitor> {
    let known = display.and_then(|display| {
        let mut all = host::monitors().ok()?.into_iter();
        all.find(|monitor| monitor.display == display)
    });
    known.map_or_else(host::current_monitor, Ok)
}

fn show_settings(open: fn(&mut Settings) -> Vec<Effect<Command>>) {
    with(|app| app.preferences(move |app| app.settings.shell.update(open)));
}

impl App {
    pub(super) fn told<T>(&self, what: &str, result: io::Result<T>) -> Option<T> {
        result
            .inspect_err(|error| self.fail(what, &error.to_string()))
            .ok()
    }

    /// The window of a capture leaves the keyboard: also to what the user has opened meanwhile.
    fn is_quiet(&self) -> bool {
        self.selection.borrow().is_some() || self.covers() || self.asking.get()
    }

    fn choose(&self, question: &Question) -> Answer {
        if self.asking.replace(true) {
            return Answer::Leave;
        }
        let answer = dialog::ask(question, self.settings.shell.window());
        self.asking.set(false);
        self.present_waiting();
        answer
    }

    fn store_trim(&self, recording: &trim::Opened, store: Store) {
        let id = recording.item.meta.created_at;
        self.captures.trim(id, &store.clone(), |stored| {
            let orders = self.captures.writer.clone();
            let cut = |from: &Path, to: &Path, range, movie: &Arc<media::Movie>, stop: &Stop| {
                media::trim(from, to, range, movie, stop)
            };
            let exports = &self.captures.exports;
            exports.write(System, orders, recording, store, cut, stored);
        });
    }
}
