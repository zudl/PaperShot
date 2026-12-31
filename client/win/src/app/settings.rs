use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use papershot_core::brand::FOLDER;
use papershot_core::captures::Busy;
use papershot_core::event::Key;
use papershot_core::geometry::Size;
use papershot_core::keymap::{ACTIONS, Action, Binding, Platform};
use papershot_core::saved::Media;
use papershot_core::settings::{self, window};
use papershot_core::surface::{Effect, Window as _};
use papershot_core::update::Act;
use papershot_core::upload::{account::Device, flow};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Security::Credentials::*;
use windows::Win32::System::Com::{StructuredStorage::*, *};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::UnregisterHotKey, Shell::*, WindowsAndMessaging::*,
};
use windows::core::{Error, GUID, HSTRING, PCWSTR, PWSTR, Result, w};

use super::{App, ESCAPE, current_monitor, hotkeys, with};
use crate::host::{self, FIXED_WINDOW_STYLE, Host, Kind};
use crate::writer::System;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const PROBE: i32 = ESCAPE + 1;

pub(super) type State = settings::State<Shell>;

pub(super) struct Shell {
    window: HWND,
    pub(super) preferences: RefCell<Option<Host<window::Window>>>,
    /// By their ids from `PROBE + 1`. All are registered anew when a recording begins: one pressed
    /// just before comes after that, and must still be known.
    shortcuts: RefCell<Vec<(&'static Action, Binding)>>,
    listener: RefCell<Option<hotkeys::Listener>>,
}

pub(super) struct Hotkey {
    window: HWND,
    id: i32,
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        let _ = unsafe { UnregisterHotKey(Some(self.window), self.id) };
    }
}

impl Shell {
    pub(super) fn new(window: HWND) -> Self {
        Self {
            window,
            preferences: RefCell::new(None),
            shortcuts: RefCell::default(),
            listener: RefCell::new(None),
        }
    }

    pub(super) fn action(&self, native: i32) -> Option<&'static Action> {
        let index = usize::try_from(native - PROBE - 1).ok()?;
        Some(self.shortcuts.borrow().get(index)?.0)
    }
}

impl settings::Shell for Shell {
    type Hotkey = Hotkey;
    const PLATFORM: Platform = Platform::Windows;

    fn has_key(&self, key: Key) -> bool {
        hotkeys::virtual_key(key).is_some()
    }

    fn register(&self, id: u32, binding: Binding) -> Option<Hotkey> {
        let native = ACTIONS.get(id as usize).map_or(PROBE, |action| {
            let mut shortcuts = self.shortcuts.borrow_mut();
            let same =
                |(known, bound): &(&Action, Binding)| known.id == action.id && *bound == binding;
            let known = shortcuts.iter().position(same);
            let index = known.unwrap_or_else(|| {
                shortcuts.push((action, binding));
                shortcuts.len() - 1
            });
            PROBE + 1 + index as i32
        });
        hotkeys::register(self.window, native, binding).ok()?;
        Some(Hotkey {
            window: self.window,
            id: native,
        })
    }

    fn login(&self) -> (bool, &'static str) {
        let Ok(command) = login_command() else {
            return (false, "Could not determine the application path.");
        };
        let mut saved = vec![0u16; command.len()];
        let mut size = (saved.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                &run_value(),
                RRF_RT_REG_SZ,
                None,
                Some(saved.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        match status {
            ERROR_SUCCESS if saved == command => (true, ""),
            ERROR_SUCCESS | ERROR_MORE_DATA => (false, "Turn on to update the saved path."),
            ERROR_FILE_NOT_FOUND => (false, ""),
            _ => (false, "Could not read the Start at login setting."),
        }
    }

    fn set_login(&self, on: bool) -> std::result::Result<(), String> {
        let status = if on {
            let command = login_command().map_err(|error| error.to_string())?;
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    RUN_KEY,
                    &run_value(),
                    REG_SZ.0,
                    Some(command.as_ptr().cast()),
                    (command.len() * 2) as u32,
                )
            }
        } else {
            let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, &run_value()) };
            if status == ERROR_FILE_NOT_FOUND {
                ERROR_SUCCESS
            } else {
                status
            }
        };
        status
            .ok()
            .map_err(|error| format!("Could not change Start at login. {error}"))
    }

    fn is_installed(&self) -> bool {
        let real = |path: PathBuf| std::fs::canonicalize(path).ok();
        let local = known_folder(&FOLDERID_LocalAppData).and_then(real);
        // A run with a folder of its own is a trial.
        let given = std::env::var_os("LOCALAPPDATA").and_then(|given| real(given.into()));
        let programs = known_folder(&FOLDERID_UserProgramFiles).and_then(real);
        let at = std::env::current_exe().ok().and_then(real);
        local.is_some()
            && local == given
            && matches!((at, programs), (Some(at), Some(programs)) if at.starts_with(&programs))
    }

    fn busy(&self) -> Option<Busy> {
        let mut busy = None;
        with(|app| busy = app.busy());
        busy
    }

    fn moment(&self, ms: u64) -> (String, String) {
        crate::library::moment(ms)
    }

    fn media(&self, kind: Media) -> Option<PathBuf> {
        known_folder(match kind {
            Media::Picture => &FOLDERID_Pictures,
            Media::Video => &FOLDERID_Videos,
        })
    }

    fn choose_folder(&self, kind: Media, at: &Path) -> Option<PathBuf> {
        let preferences = self.preferences.borrow().clone();
        let owner = preferences.and_then(|host| host.window());
        let chosen = choose_folder(owner.unwrap_or(self.window), kind, at);
        chosen.unwrap_or_else(|error| {
            super::fail(self.window, "Could not choose a folder.", &error.message());
            None
        })
    }

    fn update(&self, change: impl FnOnce(&mut window::Window) -> Vec<Effect<window::Command>>) {
        let window = self.preferences.borrow().clone();
        if let Some(window) = window {
            window.update(change);
        }
    }

    fn fail(&self, what: &'static str, why: String) {
        super::fail(self.window, what, &why);
    }
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        // Also when its disk is away.
        let path = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.as_ptr().cast()));
        Some(text.ok()?.into())
    }
}

/// `None`: the user chose nothing.
fn choose_folder(owner: HWND, kind: Media, at: &Path) -> Result<Option<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(match kind {
            Media::Picture => w!("Folder for saved pictures"),
            Media::Video => w!("Folder for saved videos"),
        })?;
        if let Ok(at) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(at), None) {
            dialog.SetFolder(&at)?;
        }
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

fn run_value() -> HSTRING {
    HSTRING::from(FOLDER)
}

fn login_command() -> std::io::Result<Vec<u16>> {
    let exe = std::env::current_exe()?;
    let quote = '"' as u16;
    Ok(std::iter::once(quote)
        .chain(exe.as_os_str().encode_wide())
        .chain([quote, 0])
        .collect())
}

impl flow::Shell for System {
    const PLATFORM: Platform = Platform::Windows;

    fn computer() -> Option<String> {
        let mut name = [0; 256];
        let mut length = name.len() as u32;
        let buffer = Some(PWSTR(name.as_mut_ptr()));
        // The other kinds are cut to 15 capital letters.
        unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, buffer, &mut length) }.ok()?;
        String::from_utf16(&name[..length as usize]).ok()
    }

    fn load(&self, base: &str) -> std::result::Result<Option<Device>, &'static str> {
        let target = HSTRING::from(format!("{FOLDER}:{base}"));
        let mut credential = std::ptr::null_mut();
        unsafe {
            if let Err(error) = CredReadW(&target, CRED_TYPE_GENERIC, None, &mut credential) {
                return if error.code() == ERROR_NOT_FOUND.to_hresult() {
                    Ok(None)
                } else {
                    Err("Could not read Windows Credential Manager.")
                };
            }
            let value = &*credential;
            let device = if value.CredentialBlobSize != 0 {
                Device::from_bytes(std::slice::from_raw_parts(
                    value.CredentialBlob,
                    value.CredentialBlobSize as usize,
                ))
            } else {
                None
            };
            CredFree(credential.cast());
            device.map(Some).ok_or("The saved credential is invalid.")
        }
    }

    fn store(&self, base: &str, device: &Device) -> std::result::Result<(), &'static str> {
        let target = HSTRING::from(format!("{FOLDER}:{base}"));
        let email = HSTRING::from(&device.email);
        let bytes = device.to_bytes();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_ptr().cast_mut()),
            CredentialBlobSize: bytes.len() as u32,
            CredentialBlob: bytes.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(email.as_ptr().cast_mut()),
            ..Default::default()
        };
        unsafe { CredWriteW(&credential, 0) }
            .map_err(|_| "Could not save to Windows Credential Manager.")
    }

    fn delete(&self, base: &str) -> std::result::Result<(), &'static str> {
        let target = HSTRING::from(format!("{FOLDER}:{base}"));
        match unsafe { CredDeleteW(&target, CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(_) => Err("Could not remove the Windows credential."),
        }
    }

    fn open_browser(&self, url: &str) -> bool {
        unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(url),
                None,
                None,
                SW_SHOWNORMAL,
            )
            .0 as isize
                > 32
        }
    }
}

impl App {
    pub(super) fn preferences(&self) -> Result<()> {
        let open_already = self.settings.shell.preferences.borrow().clone();
        if let Some(host) = open_already.filter(|host| host.window().is_some()) {
            self.hide_stage(true);
            host.show();
            self.settings.refresh();
            return Ok(());
        }
        let (width, height) = window::SIZE;
        let size = Size { width, height };
        let host = Host::open(
            Kind::FixedWindow {
                title: concat!(env!("APP_NAME"), " Settings"),
            },
            host::centred(current_monitor()?, size, FIXED_WINDOW_STYLE)?,
            self.settings.window(match microphones() {
                Ok(list) => list,
                Err(error) => {
                    self.fail("Could not list microphones.", &error.message());
                    Vec::new()
                }
            }),
            |host, command| {
                with(|app| {
                    if app.captures.account(&command) {
                        return;
                    }
                    match command {
                        window::Command::Listening(true) => {
                            if let Some(window) = host
                                .window()
                                .filter(|window| unsafe { GetForegroundWindow() == *window })
                            {
                                match hotkeys::Listener::start(window) {
                                    Ok(listener) => {
                                        app.settings.shell.listener.replace(Some(listener));
                                    }
                                    Err(error) => app.fail(
                                        "Could not listen for shortcut conflicts.",
                                        &error.message(),
                                    ),
                                }
                            }
                        }
                        window::Command::Update(Act::Restart) => app.update(),
                        window::Command::Update(Act::Show) => {
                            if let Some(ready) = app.settings.updates.ready() {
                                ready.show::<crate::update::System>(&app.system);
                            }
                        }
                        window::Command::Listening(false) | window::Command::Rebind(..) => {
                            app.settings.shell.listener.take();
                        }
                        _ => {}
                    }
                    let before = app.settings.retention_days();
                    app.settings.apply(command);
                    app.captures.rebind(&app.settings.keymap());
                    let days = app.settings.retention_days();
                    if days != before {
                        app.captures.retain(days);
                    }
                })
            },
            || {
                with(|app| {
                    app.settings.shell.preferences.take();
                    app.settings.shell.listener.take();
                    app.settings.closed();
                    app.captures.account(&window::Command::CancelConnect);
                    app.hide_stage(false);
                })
            },
        )?;
        self.hide_stage(true);
        if let Some(window) = host.window() {
            unsafe {
                let _ = SetForegroundWindow(window);
            }
        }
        self.settings.shell.preferences.replace(Some(host));
        Ok(())
    }
}

/// `None`: the machine has none.
pub(super) fn default_microphone() -> Option<String> {
    unsafe {
        let endpoints: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER).ok()?;
        let device = endpoints.GetDefaultAudioEndpoint(eCapture, eConsole).ok()?;
        let id = device.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.as_ptr().cast()));
        text
    }
}

fn microphones() -> Result<Vec<(String, String)>> {
    const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
        let devices = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut microphones = Vec::new();
        for index in 0..devices.GetCount()? {
            let device = devices.Item(index)?;
            let id = device.GetId()?;
            let identifier = id.to_string();
            CoTaskMemFree(Some(id.as_ptr().cast()));
            let store = device.OpenPropertyStore(STGM_READ)?;
            let mut property = store.GetValue(&FRIENDLY_NAME)?;
            let name = PropVariantToStringAlloc(&property);
            let _ = PropVariantClear(&mut property);
            let name = name?;
            let label = name.to_string();
            CoTaskMemFree(Some(name.as_ptr().cast()));
            microphones.push((
                identifier.map_err(Error::from)?,
                label.map_err(Error::from)?,
            ));
        }
        Ok(microphones)
    }
}
