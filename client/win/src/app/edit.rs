use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use papershot_core::brand::NAME;
use papershot_core::canvas::TextMeasure;
use papershot_core::captures::{self, Answer, Captures, Question};
use papershot_core::cloud::List;
use papershot_core::editor::trim::{Command as TrimCommand, Store, Trim};
use papershot_core::editor::{Command as EditorCommand, Editor};
use papershot_core::history::History;
use papershot_core::history::writer::{self, Opened};
use papershot_core::library::{Command as LibraryCommand, Entry, Library};
use papershot_core::saved::{Folder, Media};
use papershot_core::settings::Shell as _;
use papershot_core::settings::window::{Account, Window as Settings};
use papershot_core::surface::{Clip, Surface};
use papershot_core::tools::ToolSettings;
use papershot_core::upload::server::Server;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::Shutdown::ShutdownBlockReasonCreate;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFindLastID, ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IDCANCEL, SetForegroundWindow};
use windows::core::{HSTRING, PCWSTR};

use super::{App, current_monitor, fail, notify, with};
use crate::exchange::{self, Claim};
use crate::host::{self, Host};
use crate::recorder::file;
use crate::writer::System;
use crate::{editor, library, trim};

impl System {
    fn told<T>(&self, what: &str, result: windows::core::Result<T>) -> Option<T> {
        result
            .inspect_err(|error| {
                fail(self.window(), what, &error.message());
            })
            .ok()
    }
}

impl captures::Shell for System {
    type Host<T: Surface + 'static> = Host<T>;
    /// `HMONITOR`.
    type Display = isize;

    fn with(act: impl FnOnce(&Captures<Self>)) {
        with(|app| act(&app.captures));
    }

    fn text(&self) -> Option<Rc<dyn TextMeasure>> {
        Some(host::shared_drawing().ok()?)
    }

    fn display(&self) -> Option<isize> {
        Some(current_monitor().ok()?.0 as isize)
    }

    fn open_editor(
        &self,
        display: Option<isize>,
        opened: Opened,
        command: impl Fn(&Host<Editor>, EditorCommand) + 'static,
        closed: impl Fn() + 'static,
    ) -> Option<Host<Editor>> {
        let mut window = None;
        with(|app| {
            let (keys, tools) = (app.settings.keymap(), app.settings.tools());
            let quiet = display.is_some() && app.is_quiet();
            let open = |monitor| editor::open(monitor, quiet, opened, keys, tools, command, closed);
            let monitor = display.map_or_else(current_monitor, |at| Ok(HMONITOR(at as _)));
            window = self.told("Could not open the Editor.", monitor.and_then(open));
        });
        window
    }

    fn open_trim(
        &self,
        display: Option<isize>,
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
            let system = self.clone();
            let open = |at| trim::open(at, quiet, system, opened, keys, (store, command), closed);
            let monitor = display.map_or_else(current_monitor, |at| Ok(HMONITOR(at as _)));
            window = self.told("Could not open the recording.", monitor.and_then(open));
        });
        window
    }

    fn change(&self) -> isize {
        unsafe { GetClipboardSequenceNumber() as isize }
    }

    fn claim(&self) -> Option<Claim> {
        let claim = Claim::new(self.window());
        claim
            .inspect_err(|error| with(|app| app.captures.copy_refused(error.message())))
            .ok()
    }

    fn claim_at(&self, change: isize) -> Claim {
        Claim::at(change as u32)
    }

    fn copy_file(&self, claim: Claim, file: PathBuf) -> Result<Option<isize>, String> {
        sequence(claim.files(self.window(), &[file]))
    }

    fn replace(&self, change: isize, clip: Clip) -> Result<Option<isize>, String> {
        sequence(exchange::replace(self.window(), change as u32, clip))
    }

    fn clear(&self, change: isize) -> Option<isize> {
        let cleared = exchange::clear(self.window(), change as u32);
        let cleared = cleared.inspect_err(|_| {
            let what = "The old version is still on the clipboard.";
            fail(
                self.window(),
                what,
                "Copy again when the changes are saved.",
            );
        });
        cleared.ok()?.map(|number| number as isize)
    }

    fn reveal(&self, files: Vec<PathBuf>) {
        let system = self.clone();
        std::thread::spawn(move || {
            let shown = host::UiThread::new().and_then(|_thread| reveal(&files));
            if let Err(error) = shown {
                writer::Shell::fail(&system, "Could not show the file.", error.message());
            }
        });
    }

    fn folder(&self, kind: Media) -> Option<Folder> {
        let mut folder = None;
        with(|app| folder = app.settings.folder(kind));
        folder
    }

    fn show_general(&self) {
        with(|app| {
            let open = self.told("Could not open the settings.", app.preferences());
            if open.is_some() {
                app.settings.shell.update(Settings::open_general);
            }
        });
    }

    fn cancel(&self) {
        with(App::cancel);
    }

    fn nothing(&self, why: &str) {
        notify(self.window(), why);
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
        with(|app| {
            let open = self.told("Could not open the settings.", app.preferences());
            if open.is_some() {
                app.settings.shell.update(Settings::open_account);
            }
        });
    }

    fn show_server(&self) {
        with(|app| {
            let open = self.told("Could not open the settings.", app.preferences());
            if open.is_some() {
                app.settings.shell.update(Settings::open_server);
            }
        });
    }

    fn set_server(&self, server: Option<Server>) -> Result<(), String> {
        let mut result = Ok(());
        with(|app| result = app.settings.set_server(server));
        result
    }

    fn server_checked(&self, result: Option<Result<(), String>>) {
        with(|app| app.settings.server_checked(result));
    }

    fn expiry_days(&self) -> Option<u16> {
        let mut days = None;
        with(|app| days = app.settings.upload_expiry_days());
        days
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
            window = self.told(
                "Could not open the Library.",
                current_monitor().and_then(open),
            );
        });
        window
    }

    fn entries(history: &History, list: &List) -> Vec<Entry> {
        library::entries(history, list)
    }

    fn publish(temp: &Path, to: &Path) -> io::Result<()> {
        library::publish(temp, to)
    }
}

/// Free with `ILFree`.
fn id_list(path: &Path) -> windows::core::Result<*mut ITEMIDLIST> {
    let mut id = std::ptr::null_mut();
    unsafe { SHParseDisplayName(&HSTRING::from(path), None, &mut id, 0, None)? };
    Ok(id)
}

fn reveal(files: &[PathBuf]) -> windows::core::Result<()> {
    let mut folders = BTreeMap::<&Path, Vec<&Path>>::new();
    for file in files {
        folders
            .entry(file.parent().unwrap_or(file))
            .or_default()
            .push(file);
    }
    let mut result = Ok(());
    for (folder, files) in folders {
        let shown = id_list(folder).and_then(|folder| unsafe {
            // One that went meanwhile does not hide the others.
            let items: Vec<_> = files
                .into_iter()
                .filter_map(|file| id_list(file).ok())
                .collect();
            let names: Vec<_> = items
                .iter()
                .map(|item| ILFindLastID(*item).cast_const())
                .collect();
            let shown = SHOpenFolderAndSelectItems(folder, Some(&names), 0);
            for id in items.into_iter().chain([folder]) {
                ILFree(Some(id));
            }
            shown
        });
        result = result.and(shown);
    }
    result
}

fn dialog(tray: HWND, question: &Question) -> windows::core::Result<Answer> {
    const ACT: i32 = 100;
    const MORE: i32 = 101;
    let [title, details, act, more, leave] = [
        question.title.as_str(),
        &question.details,
        question.act,
        question.more.unwrap_or_default(),
        question.leave,
    ]
    .map(HSTRING::from);
    let name = HSTRING::from(NAME);
    let button = |id, text: &HSTRING| TASKDIALOG_BUTTON {
        nButtonID: id,
        pszButtonText: PCWSTR(text.as_ptr()),
    };
    // Esc presses the button with this id.
    let mut buttons = vec![button(ACT, &act), button(IDCANCEL.0, &leave)];
    if question.more.is_some() {
        buttons.insert(1, button(MORE, &more));
    }
    let mut pressed = 0;
    unsafe {
        // The window it is about takes no input meanwhile.
        let active = GetActiveWindow();
        let owner = if active.is_invalid() { tray } else { active };
        let foreground = GetForegroundWindow();
        let _ = SetForegroundWindow(owner);
        let shown = TaskDialogIndirect(
            &TASKDIALOGCONFIG {
                cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
                hwndParent: owner,
                dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT,
                pszWindowTitle: PCWSTR(name.as_ptr()),
                pszMainInstruction: PCWSTR(title.as_ptr()),
                pszContent: PCWSTR(details.as_ptr()),
                cButtons: buttons.len() as u32,
                pButtons: buttons.as_ptr(),
                nDefaultButton: if question.careful { IDCANCEL.0 } else { ACT },
                ..Default::default()
            },
            Some(&mut pressed),
            None,
            None,
        );
        // The tray has no window to see: the keyboard would stay with it.
        if !foreground.is_invalid() {
            let _ = SetForegroundWindow(foreground);
        }
        shown?;
    }
    Ok(match pressed {
        ACT => Answer::Act,
        MORE => Answer::More,
        _ => Answer::Leave,
    })
}

fn sequence(copied: windows::core::Result<Option<u32>>) -> Result<Option<isize>, String> {
    copied
        .map(|number| number.map(|number| number as isize))
        .map_err(|error| error.message())
}

impl App {
    /// The window of a capture leaves the keyboard: also to what the user has opened meanwhile.
    fn is_quiet(&self) -> bool {
        self.selection.borrow().is_some() || self.covers() || self.asking.get()
    }

    fn choose(&self, question: &Question) -> Answer {
        if self.ending.get() {
            // Windows shows it beside «Shut down anyway».
            let _ =
                unsafe { ShutdownBlockReasonCreate(self.window, &HSTRING::from(&question.title)) };
            return Answer::Leave;
        }
        if self.asking.replace(true) {
            return Answer::Leave;
        }
        let answer = dialog(self.window, question);
        self.asking.set(false);
        self.present_waiting();
        answer.unwrap_or_else(|error| {
            self.fail(&question.title, &error.message());
            Answer::Leave
        })
    }

    fn store_trim(&self, recording: &trim::Opened, store: Store) {
        let id = recording.item.meta.created_at;
        self.captures.trim(id, &store, |stored| {
            self.captures.exports.write(
                self.system.clone(),
                self.captures.writer.clone(),
                recording,
                store,
                |from, to, range, movie| file::trim(from, to, range, movie),
                stored,
            );
        });
    }

    /// `gone`: a window nobody can see but the pointer hits, now closed.
    pub(crate) fn paint_failed(&self, gone: bool, why: &str) {
        let what = if gone {
            "Could not show the window."
        } else {
            "Could not draw the window. The edits are kept."
        };
        self.fail(what, why);
    }
}
