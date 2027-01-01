use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use papershot_core::brand::NAME;
use papershot_core::canvas::TextMeasure;
use papershot_core::captures::{self, Answer, Captures, Place, Question};
use papershot_core::cloud::List;
use papershot_core::editor::trim::{Command as TrimCommand, Store, Trim};
use papershot_core::editor::{Command as EditorCommand, Editor};
use papershot_core::history::History;
use papershot_core::history::writer::{self, Opened};
use papershot_core::library::{Command as LibraryCommand, Entry, Library};
use papershot_core::saved::{Media, Wanted};
use papershot_core::settings::Shell as _;
use papershot_core::settings::window::{Account, Window as Settings};
use papershot_core::surface::{Clip, Surface};
use papershot_core::tools::ToolSettings;
use papershot_core::upload::server::Server;
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::System::Shutdown::ShutdownBlockReasonCreate;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IDCANCEL, SetForegroundWindow};
use windows::core::{GUID, HSTRING, Interface, PCWSTR};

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

    fn claimed(&self, claim: &Claim) -> Option<isize> {
        Some(claim.0 as isize)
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
            let what = "The old copy is still on the clipboard.";
            fail(
                self.window(),
                what,
                "Another application uses the clipboard.",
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

    fn ask_where(&self, over: Option<&Place<Self>>, wanted: &Wanted) -> Option<PathBuf> {
        let over = over.and_then(|place| match place {
            Place::Editor(editor) => editor.window(),
            Place::Trim(trim) => trim.window(),
        });
        let mut chosen = None;
        with(|app| {
            if app.asking.replace(true) {
                return;
            }
            let answer = in_front(app.window, over, |owner| {
                ask_where(owner, wanted, |open| {
                    app.chooser.replace(Some(open));
                })
            });
            app.chooser.take();
            app.asking.set(false);
            if app.quits.take() {
                let system = self.clone();
                writer::Shell::post(self, move || {
                    with(|app| {
                        system.told("Could not quit.", app.quit());
                    });
                });
            }
            app.present_waiting();
            chosen = self.told("Could not open Save As.", answer).flatten();
        });
        chosen
    }

    fn show_general(&self) {
        with(|app| {
            let open = self.told("Could not open Settings.", app.preferences());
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
            let open = self.told("Could not open Settings.", app.preferences());
            if open.is_some() {
                app.settings.shell.update(Settings::open_account);
            }
        });
    }

    fn show_server(&self) {
        with(|app| {
            let open = self.told("Could not open Settings.", app.preferences());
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
    fn day(at: u64) -> String {
        library::day(at)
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

/// `act` shows a dialog over `over`, else over our active window: it takes no input meanwhile.
fn in_front<T>(tray: HWND, over: Option<HWND>, act: impl FnOnce(HWND) -> T) -> T {
    unsafe {
        let active = over.unwrap_or_else(|| GetActiveWindow());
        let owner = if active.is_invalid() { tray } else { active };
        let foreground = GetForegroundWindow();
        let _ = SetForegroundWindow(owner);
        let answer = act(owner);
        // The tray has no window to see: the keyboard would stay with it.
        if !foreground.is_invalid() {
            let _ = SetForegroundWindow(foreground);
        }
        answer
    }
}

/// Windows remembers the last folder by this id, one for both dialogs.
const DIALOG: GUID = GUID::from_u128(0x6b1f0f0e_52c4_4d0b_9a63_2f8e1c7d9a45);

/// `None`: canceled.
fn ask_where(
    owner: HWND,
    wanted: &Wanted,
    opens: impl FnOnce(IOleWindow),
) -> windows::core::Result<Option<PathBuf>> {
    unsafe {
        let (dialog, options): (IFileDialog, _) = match wanted {
            Wanted::File(file) => {
                let dialog: IFileSaveDialog =
                    CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
                let kind = file.extension().unwrap_or_default().to_string_lossy();
                let title = HSTRING::from(kind.to_uppercase());
                let (pattern, kind) = (HSTRING::from(format!("*.{kind}")), HSTRING::from(&*kind));
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                    pszName: PCWSTR(title.as_ptr()),
                    pszSpec: PCWSTR(pattern.as_ptr()),
                }])?;
                dialog.SetDefaultExtension(&kind)?;
                dialog.SetFileName(&HSTRING::from(file.file_name().unwrap_or_default()))?;
                (dialog.cast()?, FOS_OVERWRITEPROMPT | FOS_STRICTFILETYPES)
            }
            Wanted::Folder(count) => {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
                let title = format!("Choose a folder for {count} captures");
                dialog.SetTitle(&HSTRING::from(title))?;
                (dialog.cast()?, FOS_PICKFOLDERS)
            }
        };
        dialog.SetClientGuid(&DIALOG)?;
        dialog.SetOptions(dialog.GetOptions()? | options | FOS_FORCEFILESYSTEM)?;
        let first = match wanted.media() {
            Media::Picture => &FOLDERID_Pictures,
            Media::Video => &FOLDERID_Videos,
        };
        // Only until it remembers one.
        if let Ok(first) = SHGetKnownFolderItem::<IShellItem>(first, KF_FLAG_DEFAULT, None) {
            dialog.SetDefaultFolder(&first)?;
        }
        opens(dialog.cast()?);
        match dialog.Show(Some(owner)) {
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            result => result?,
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let chosen = path.to_string();
        CoTaskMemFree(Some(path.as_ptr().cast()));
        Ok(Some(chosen?.into()))
    }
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
    in_front(tray, None, |owner| unsafe {
        TaskDialogIndirect(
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
        )
    })?;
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
        let timeline = &recording.timeline;
        let pictures = store.range.map_or(0, |range| {
            timeline.frame_at(range.end - 1) + 1 - timeline.frame_at(range.start)
        });
        self.captures.trim(id, &store.clone(), |stored| {
            self.captures.exports.write(
                self.system.clone(),
                self.captures.writer.clone(),
                recording,
                store,
                move |from, to, range, movie, stop| {
                    file::trim(from, to, range, movie, pictures, stop)
                },
                stored,
            );
        });
    }

    /// `gone`: a window nobody can see but the pointer hits, now closed.
    pub(crate) fn paint_failed(&self, gone: bool, why: &str) {
        let what = if gone {
            "Could not show the window."
        } else {
            "Could not draw the window. Your edits are kept."
        };
        self.fail(what, why);
    }
}
