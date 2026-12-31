use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::brand;
use crate::captures::Busy;
use crate::event::Key;
use crate::history::write_atomic;
use crate::keymap::{ACTIONS, Action, BindError, Binding, Keymap, Platform, Scope};
use crate::saved::{self, Folder, Media};
use crate::surface::Effect;
use crate::tools::ToolSettings;
use crate::update::{Act, News, Step, Updates};
use crate::upload::server::{self, Choice, Server};
use crate::upload::ways::Ways;

pub mod window;

use window::{Account, Command, Window};

pub const DEFAULT_RETENTION_DAYS: u16 = 180;
pub const RETENTION_DAYS: std::ops::RangeInclusive<u16> = 1..=365;
pub const FILE: &str = "settings.json";
const FORMAT: u64 = 1;
/// What can be chosen for a link while the limit of the server is not known.
const UPLOAD_EXPIRY_DAYS: u16 = 30;
pub const FRAME_RATES: [u8; 5] = [10, 15, 24, 30, 60];
pub const GIF_FRAME_RATES: std::ops::RangeInclusive<u8> = 5..=30;
pub const GIF_WIDTHS: std::ops::RangeInclusive<u16> = 480..=1920;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    #[default]
    Mp4,
    Gif,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Scale {
    #[default]
    Native,
    OneX,
    Height1080,
    Height720,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Quality {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Recording {
    pub format: Format,
    pub frame_rate: u8,
    pub scale: Scale,
    pub quality: Quality,
    pub system_sound: bool,
    pub microphone: Option<String>,
    pub cursor: bool,
    pub click_highlight: bool,
    pub gif_frame_rate: u8,
    pub gif_max_width: u16,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            format: Format::Mp4,
            frame_rate: 30,
            scale: Scale::Native,
            quality: Quality::Medium,
            system_sound: false,
            microphone: None,
            cursor: true,
            click_highlight: false,
            gif_frame_rate: 15,
            gif_max_width: 960,
        }
    }
}

impl Recording {
    fn validated(self) -> Option<Self> {
        (FRAME_RATES.contains(&self.frame_rate)
            && GIF_FRAME_RATES.contains(&self.gif_frame_rate)
            && GIF_WIDTHS.contains(&self.gif_max_width)
            && self.microphone.as_ref().is_none_or(|id| !id.is_empty()))
        .then_some(self)
    }
}

/// For saved files. `None`: the default, wherever the system has it now.
#[derive(Clone, Default)]
pub struct Folders {
    pictures: Option<PathBuf>,
    videos: Option<PathBuf>,
}

impl Folders {
    fn from_value(value: &Value) -> Self {
        let folder = |name| field::<PathBuf>(value, name).filter(|path| path.is_absolute());
        Self {
            pictures: folder("pictures"),
            videos: folder("videos"),
        }
    }

    fn to_value(&self) -> Option<Value> {
        let mut value = json!({});
        for (name, folder) in [("pictures", &self.pictures), ("videos", &self.videos)] {
            if let Some(path) = folder.as_ref().and_then(|path| path.to_str()) {
                value[name] = path.into();
            }
        }
        value
            .as_object()
            .is_some_and(|all| !all.is_empty())
            .then_some(value)
    }

    fn of(&mut self, kind: Media) -> &mut Option<PathBuf> {
        match kind {
            Media::Picture => &mut self.pictures,
            Media::Video => &mut self.videos,
        }
    }
}

#[derive(Clone)]
pub struct Settings {
    pub retention_days: u16,
    /// `None`: not chosen, the server decides.
    pub upload_expiry_days: Option<u16>,
    pub keys: Rc<Keymap>,
    pub tools: ToolSettings,
    pub recording: Recording,
    pub server: Choice,
    pub check_updates: bool,
    pub folders: Folders,
    /// Other addresses of the server, from the user.
    pub reserve: Vec<String>,
    /// Of a newer version: read, never written.
    newer: bool,
    /// A new installation that did not start from its place yet: there it is to start at login.
    login_due: bool,
}

impl Settings {
    pub fn defaults(platform: Platform) -> Self {
        Self::from_value(&Value::Null, platform)
    }

    pub fn load(path: &Path, platform: Platform) -> io::Result<Self> {
        let value = match fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(value) if value.is_object() => value,
                _ => {
                    return Ok(Self {
                        retention_days: *RETENTION_DAYS.end(),
                        server: Choice::unknown(),
                        ..Self::defaults(platform)
                    });
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
            Err(error) => return Err(error),
        };
        let mut settings = Self::from_value(&value, platform);
        // Refused: tried again at the next start.
        if settings.preset(brand::PRESET)
            && let Err(error) = settings.save(path)
        {
            eprintln!("The server is not in the settings: {error}");
        }
        Ok(settings)
    }

    /// Whether `address` has become the server: there was none.
    fn preset(&mut self, address: Option<&str>) -> bool {
        let Some(address) = address.filter(|_| self.server == Choice::BuiltIn) else {
            return false;
        };
        self.server = Choice::Own(Server {
            address: address.into(),
            key: String::new(),
            name: server::host(address).into(),
            max_file_bytes: 0,
            max_expiry_days: UPLOAD_EXPIRY_DAYS,
        });
        true
    }

    pub fn max_expiry_days(&self) -> u16 {
        match &self.server {
            Choice::BuiltIn => UPLOAD_EXPIRY_DAYS,
            Choice::Own(server) => server.max_expiry_days,
            Choice::Broken(_) => u16::MAX,
        }
    }

    fn from_value(value: &Value, platform: Platform) -> Self {
        let mut settings = Self {
            retention_days: field(value, "retentionDays")
                .filter(|days| RETENTION_DAYS.contains(days))
                .unwrap_or_else(|| {
                    if value.get("retentionDays").is_some() {
                        *RETENTION_DAYS.end()
                    } else {
                        DEFAULT_RETENTION_DAYS
                    }
                }),
            upload_expiry_days: field(value, "uploadExpiryDays").filter(|days| *days > 0),
            keys: Rc::new(Keymap::from_settings(platform, value.get("keys"))),
            tools: field(value, "tools")
                .and_then(ToolSettings::validated)
                .unwrap_or_default(),
            recording: field::<Recording>(value, "recording")
                .and_then(Recording::validated)
                .unwrap_or_default(),
            server: Choice::from_value(value.get("server").unwrap_or(&Value::Null)),
            check_updates: field(value, "checkUpdates").unwrap_or(true),
            folders: Folders::from_value(value.get("saveTo").unwrap_or(&Value::Null)),
            reserve: field(value, "reserve").unwrap_or_default(),
            newer: field::<u64>(value, "format").is_some_and(|format| format > FORMAT),
            login_due: field(value, "loginDue").unwrap_or(false),
        };
        let limit = settings.max_expiry_days();
        settings.upload_expiry_days = settings.upload_expiry_days.map(|days| days.min(limit));
        settings
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if self.newer {
            return Ok(());
        }
        let mut value = json!({
            "format": FORMAT,
            "retentionDays": self.retention_days,
            "tools": self.tools,
            "recording": self.recording,
            "checkUpdates": self.check_updates,
        });
        if let Some(days) = self.upload_expiry_days {
            value["uploadExpiryDays"] = days.into();
        }
        if let Some(keys) = self.keys.to_settings() {
            value["keys"] = keys;
        }
        if let Some(server) = self.server.to_value() {
            value["server"] = server;
        }
        if let Some(folders) = self.folders.to_value() {
            value["saveTo"] = folders;
        }
        if !self.reserve.is_empty() {
            value["reserve"] = json!(self.reserve);
        }
        if self.login_due {
            value["loginDue"] = true.into();
        }
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        write_atomic(path, &serde_json::to_vec_pretty(&value)?)
    }
}

fn field<T: DeserializeOwned>(value: &Value, name: &str) -> Option<T> {
    T::deserialize(value.get(name)?).ok()
}

pub trait Shell {
    /// A registered shortcut, until dropped.
    type Hotkey;

    const PLATFORM: Platform;

    fn has_key(&self, key: Key) -> bool;
    /// `None`: another application has it.
    fn register(&self, id: u32, binding: Binding) -> Option<Self::Hotkey>;
    /// The keys of a global shortcut that the system keeps itself, whatever ours are. `None`: ours
    /// count.
    fn given(&self, _: &Action) -> Option<String> {
        None
    }
    /// Shows where the user changes those.
    fn configure(&self) {}
    /// Whether the app starts at login, and a note on it.
    fn login(&self) -> (bool, &'static str);
    fn set_login(&self, on: bool) -> Result<(), String>;
    /// Whether the system waits for the user to allow it, in settings of its own.
    fn login_waits(&self) -> bool {
        false
    }
    fn open_login_items(&self) {}
    /// Whether it runs from where applications are installed, for the user whose session it is.
    fn is_installed(&self) -> bool;
    fn media(&self, kind: Media) -> Option<PathBuf>;
    /// What an update has to wait for.
    fn busy(&self) -> Option<Busy>;
    /// Day and time in the zone of the user.
    fn moment(&self, ms: u64) -> (String, String);
    /// Asks for a folder, beginning at `at`. `None`: nothing chosen.
    fn choose_folder(&self, kind: Media, at: &Path) -> Option<PathBuf>;
    fn update(&self, change: impl FnOnce(&mut Window) -> Vec<Effect<Command>>);
    fn fail(&self, what: &'static str, why: String);
}

pub struct State<S: Shell> {
    pub shell: S,
    path: PathBuf,
    value: RefCell<Settings>,
    registered: RefCell<Vec<S::Hotkey>>,
    taken: RefCell<Vec<(&'static str, Binding)>>,
    listening: Cell<bool>,
    account: RefCell<(Account, String)>,
    pub updates: Updates,
    pub ways: Arc<Ways>,
}

impl<S: Shell> State<S> {
    pub fn load(path: PathBuf, shell: S) -> Self {
        let value = Settings::load(&path, S::PLATFORM).unwrap_or_else(|error| {
            shell.fail("Could not read settings.", error.to_string());
            Settings {
                retention_days: *RETENTION_DAYS.end(),
                server: Choice::unknown(),
                ..Settings::defaults(S::PLATFORM)
            }
        });
        let updates = Updates::default();
        let origin = value.server.origin();
        if value.newer {
            shell.fail(
                concat!("The settings are of a newer ", env!("APP_NAME"), "."),
                "They are used as far as this one knows them. Changes are lost when it quits. \
                 Update it."
                    .into(),
            );
        }
        let key = match &value.server {
            Choice::Own(server) => server.key.as_str(),
            _ => "",
        };
        let file = path.with_file_name("reserve.json");
        let ways = Ways::load(file, origin.as_deref(), key, value.reserve.clone());
        updates.set_on(value.check_updates);
        Self {
            updates,
            ways: Arc::new(ways),
            shell,
            path,
            value: RefCell::new(value),
            registered: RefCell::default(),
            taken: RefCell::default(),
            listening: Cell::default(),
            account: RefCell::default(),
        }
    }

    /// At every start. `new`: the folder of the application was not there before. A new installation
    /// starts at login; asked of the system once, so whoever turns it off has it off for good.
    pub fn started(&self, new: bool) {
        let mut next = self.value.borrow().clone();
        let due = new || next.login_due;
        let installed = due && self.shell.is_installed();
        next.login_due = due && !installed;
        let changed = next.login_due != self.value.borrow().login_due;
        // First the note that it is done: a loss after it leaves the login off.
        if changed && self.save(next).is_err() {
            return;
        }
        if installed {
            // The switch shows what became of it.
            let _ = self.shell.set_login(true);
        }
    }

    pub fn keymap(&self) -> Rc<Keymap> {
        self.value.borrow().keys.clone()
    }

    pub fn retention_days(&self) -> u16 {
        self.value.borrow().retention_days
    }

    /// `None`: the system does not say.
    pub fn folder(&self, kind: Media) -> Option<Folder> {
        let chosen = self.value.borrow_mut().folders.of(kind).clone();
        let default = chosen.is_none();
        let path = chosen.or_else(|| Some(saved::default_in(&self.shell.media(kind)?)))?;
        Some(Folder { path, default })
    }

    fn choose_folder(&self, kind: Media) -> Option<Result<(), String>> {
        let now = self.folder(kind).map(|folder| folder.path);
        // The default one is not there before the first file.
        let mut there = now.as_deref();
        while let Some(path) = there.filter(|path| !path.is_dir()) {
            there = path.parent();
        }
        let chosen = self
            .shell
            .choose_folder(kind, there.unwrap_or(Path::new("")))?;
        if chosen.to_str().is_none() {
            return Some(Err("The name of this folder cannot be stored.".into()));
        }
        if let Err(error) = saved::try_out(&chosen) {
            return Some(Err(format!("Cannot write to this folder. {error}")));
        }
        let media = self.shell.media(kind);
        let default = media.is_some_and(|media| saved::default_in(&media) == chosen);
        let mut next = self.value.borrow().clone();
        *next.folders.of(kind) = (!default).then_some(chosen);
        Some(self.save(next))
    }

    pub fn upload_expiry_days(&self) -> Option<u16> {
        self.value.borrow().upload_expiry_days
    }

    pub fn server(&self) -> Choice {
        self.value.borrow().server.clone()
    }

    /// `None`: the built-in one.
    pub fn set_server(&self, server: Option<Server>) -> Result<(), String> {
        let mut next = self.value.borrow().clone();
        let key = server.as_ref().map_or("", |server| &server.key);
        if key.is_empty() || key != self.ways.known().key {
            next.reserve.clear();
        }
        next.server = server.map_or(Choice::BuiltIn, Choice::Own);
        let limit = next.max_expiry_days();
        next.upload_expiry_days = next.upload_expiry_days.map(|days| days.min(limit));
        self.save(next)?;
        self.shell
            .update(|window| window.applied(&self.value.borrow(), Ok(())));
        Ok(())
    }

    pub fn recording(&self) -> Recording {
        self.value.borrow().recording.clone()
    }

    pub fn tools(&self) -> ToolSettings {
        self.value.borrow().tools.clone()
    }

    pub fn set_account(&self, account: Account, note: String) {
        self.account.replace((account, note));
        self.shell.update(|window| self.present_account(window));
    }

    pub fn set_recording(&self, recording: Recording) -> Result<(), String> {
        let mut next = self.value.borrow().clone();
        next.recording = recording;
        self.save(next)?;
        self.shell
            .update(|window| window.applied(&self.value.borrow(), Ok(())));
        Ok(())
    }

    pub fn remember(&self, change: &[ToolSettings; 2]) {
        let mut next = self.value.borrow().clone();
        next.tools.merge(change);
        if let Err(error) = self.save(next) {
            self.shell.fail("Could not save the settings.", error);
        }
    }

    pub fn server_checked(&self, result: Option<Result<(), String>>) {
        self.shell.update(|window| window.set_checked(result));
    }

    /// The id of a shortcut is the index of its action.
    pub fn register(&self) {
        self.registered.borrow_mut().clear();
        let mut taken = self.taken.borrow_mut();
        taken.clear();
        let mut registered = self.registered.borrow_mut();
        let keys = self.keymap();
        for (index, action) in ACTIONS.iter().enumerate() {
            if action.scope != Scope::Global {
                continue;
            }
            for &binding in keys.bindings(action) {
                match self.shell.register(index as u32, binding) {
                    Some(hotkey) => registered.push(hotkey),
                    None => taken.push((action.id, binding)),
                }
            }
        }
        self.listening.set(false);
    }

    pub fn taken(&self, action: &Action) -> bool {
        self.taken.borrow().iter().any(|(id, _)| *id == action.id)
    }

    fn save(&self, next: Settings) -> Result<(), String> {
        next.save(&self.path)
            .map_err(|error| format!("Could not save settings. {error}"))?;
        self.updates.set_on(next.check_updates);
        self.value.replace(next);
        Ok(())
    }

    /// `microphones`: device id and name.
    pub fn window(&self, microphones: Vec<(String, String)>) -> Window {
        let mut window = Window::new(&self.value.borrow(), microphones);
        self.present_account(&mut window);
        self.present(&mut window, self.step());
        window
    }

    pub fn update_heard(&self, news: News) {
        self.updates.heard(news);
        self.refresh_update();
    }

    pub fn refresh_update(&self) {
        let step = self.step();
        self.shell.update(|window| window.set_step(step));
    }

    /// Its window is open with something typed and not in use yet.
    pub fn unconfirmed(&self) -> bool {
        let mut unconfirmed = false;
        self.shell.update(|window| {
            unconfirmed = window.unconfirmed();
            Vec::new()
        });
        unconfirmed
    }

    pub fn refresh(&self) {
        let step = self.step();
        self.shell.update(|window| self.present(window, step));
    }

    /// Before the window is changed: whether something is typed in it is asked of it.
    fn step(&self) -> Step {
        let moment = |ms| self.shell.moment(ms);
        self.updates.step(S::PLATFORM, self.shell.busy(), moment)
    }

    pub fn closed(&self) {
        if self.listening.get() {
            self.register();
        }
    }

    pub fn apply(&self, command: Command) {
        let mut next = self.value.borrow().clone();
        let result = match command {
            Command::Listening(true) => {
                self.listening.set(true);
                self.registered.borrow_mut().clear();
                return;
            }
            Command::Listening(false) => {
                self.register();
                self.refresh();
                return;
            }
            Command::Shown => return self.refresh(),
            Command::Login(on) => {
                let decided = match std::mem::take(&mut next.login_due) {
                    true => self.save(next),
                    false => Ok(()),
                };
                decided.and_then(|()| self.shell.set_login(on))
            }
            Command::AllowLogin => return self.shell.open_login_items(),
            Command::ChooseFolder(kind) => match self.choose_folder(kind) {
                Some(result) => result,
                None => return,
            },
            Command::Retention(days) => {
                next.retention_days = days;
                self.save(next)
            }
            Command::CheckUpdates(on) => {
                next.check_updates = on;
                self.save(next)
            }
            Command::Update(act) => {
                if act == Act::Check {
                    self.updates.check();
                }
                self.refresh();
                return;
            }
            Command::UploadExpiry(days) => {
                next.upload_expiry_days = Some(days);
                self.save(next)
            }
            Command::Connect
            | Command::CancelConnect
            | Command::Disconnect
            | Command::OpenWeb
            | Command::CheckServer(_)
            | Command::DefaultServer => return,
            Command::ResetSettings => {
                // A shorter time would delete captures.
                let (retention_days, newer) = (next.retention_days, next.newer);
                let result = self.save(Settings {
                    retention_days,
                    newer,
                    ..Settings::defaults(S::PLATFORM)
                });
                self.ways.set_own(Vec::new());
                self.register();
                result
            }
            Command::Reserve(own) => {
                next.reserve = own.clone();
                let result = self.save(next);
                if result.is_ok() {
                    self.ways.set_own(own);
                }
                result
            }
            Command::Recording(recording) => {
                next.recording = recording;
                self.save(next)
            }
            command @ (Command::Reset(_) | Command::ResetAll | Command::Rebind(_, _)) => {
                let result = self.change_keys(next, command);
                self.register();
                result
            }
        };
        let step = self.step();
        self.shell.update(|window| {
            let mut out = self.present(window, step);
            out.extend(window.applied(&self.value.borrow(), result));
            out
        });
    }

    fn change_keys(&self, mut next: Settings, command: Command) -> Result<(), String> {
        let mut map = next.keys.as_ref().clone();
        let action = match command {
            Command::Rebind(action, binding) => {
                map.rebind(action, binding).map_err(bind_error)?;
                Some(action)
            }
            Command::Reset(action) => {
                map.reset(action).map_err(bind_error)?;
                Some(action)
            }
            Command::ResetAll => {
                map.reset_all();
                None
            }
            _ => unreachable!(),
        };
        if let Some(action) = action.filter(|action| action.scope == Scope::Global) {
            if self.shell.given(action).is_some() {
                self.shell.configure();
                return Err(
                    "This shortcut is managed by the system. Change it in system settings.".into(),
                );
            }
            let previous = next.keys.bindings(action);
            for &binding in map
                .bindings(action)
                .iter()
                .filter(|binding| !previous.contains(binding))
            {
                if !self.shell.has_key(binding.key) {
                    return Err("This key is unavailable on this keyboard.".into());
                }
                if self.shell.register(ACTIONS.len() as u32, binding).is_none() {
                    return Err(format!(
                        "{} is taken by {} or another app.",
                        binding.label(S::PLATFORM),
                        S::PLATFORM.name()
                    ));
                }
            }
        }
        next.keys = Rc::new(map);
        self.save(next)
    }

    fn present_account(&self, window: &mut Window) -> Vec<Effect<Command>> {
        let (account, note) = &*self.account.borrow();
        window.set_account(account.clone(), note.clone())
    }

    fn present(&self, window: &mut Window, step: Step) -> Vec<Effect<Command>> {
        window.set_ways(self.ways.known());
        let (login, note) = self.shell.login();
        window.set_login(login, note.into(), self.shell.login_waits());
        window.set_updates(self.value.borrow().check_updates);
        window.set_step(step);
        let home = std::env::home_dir();
        window.set_folders([Media::Picture, Media::Video].map(|kind| {
            self.folder(kind)
                .map(|folder| saved::shown(&folder.path, home.as_deref()))
                .unwrap_or_default()
        }));
        let keys = self.keymap();
        let taken = self.taken.borrow();
        window.set_shortcuts(|action| {
            if let Some(given) = self.shell.given(action) {
                return (given, false);
            }
            let bindings = keys.bindings(action);
            let describe = |&binding: &Binding| {
                let label = binding.label(S::PLATFORM);
                if taken.contains(&(action.id, binding)) {
                    format!("{label} · Taken")
                } else {
                    label
                }
            };
            let label = if bindings.is_empty() {
                "Not set".into()
            } else {
                bindings
                    .iter()
                    .map(describe)
                    .collect::<Vec<_>>()
                    .join(" / ")
            };
            (label, bindings != action.defaults(S::PLATFORM))
        })
    }
}

fn bind_error(error: BindError) -> String {
    match error {
        BindError::Conflict { action, .. } => {
            let title = ACTIONS
                .iter()
                .find(|row| row.id == action)
                .map_or(action, |row| row.title);
            format!("Already used by {title}.")
        }
        BindError::InvalidBinding(_) => "This shortcut is reserved or needs a modifier.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct System;

    thread_local! {
        static MEDIA: RefCell<Option<PathBuf>> = RefCell::default();
        static CHOSEN: RefCell<Option<PathBuf>> = RefCell::default();
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
        static LOGIN: RefCell<Vec<bool>> = RefCell::default();
    }

    impl Shell for System {
        type Hotkey = ();
        const PLATFORM: Platform = Platform::Mac;

        fn has_key(&self, _: Key) -> bool {
            true
        }
        fn register(&self, _: u32, _: Binding) -> Option<()> {
            Some(())
        }
        fn login(&self) -> (bool, &'static str) {
            (false, "")
        }
        fn set_login(&self, on: bool) -> Result<(), String> {
            LOGIN.with_borrow_mut(|all| all.push(on));
            Ok(())
        }
        fn is_installed(&self) -> bool {
            INSTALLED.get()
        }
        fn media(&self, _: Media) -> Option<PathBuf> {
            MEDIA.with_borrow(Clone::clone)
        }
        fn busy(&self) -> Option<Busy> {
            None
        }
        fn moment(&self, _: u64) -> (String, String) {
            Default::default()
        }
        fn choose_folder(&self, _: Media, _: &Path) -> Option<PathBuf> {
            CHOSEN.with_borrow(Clone::clone)
        }
        fn update(&self, _: impl FnOnce(&mut Window) -> Vec<Effect<Command>>) {}
        fn fail(&self, what: &'static str, _: String) {
            panic!("{what}");
        }
    }

    #[test]
    fn a_change_of_the_tools_is_in_the_file_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"retentionDays":7}"#).unwrap();
        let load = || State::load(path.clone(), System);
        let state = load();
        let mut changed = state.tools();
        changed.tool = crate::tools::Tool::Ellipse;
        state.remember(&[state.tools(), changed.clone()]);
        assert_eq!(load().tools(), changed);
        assert_eq!(load().retention_days(), 7);
    }

    #[test]
    fn a_default_folder_follows_the_system_and_a_chosen_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let load = || State::load(path.clone(), System);
        let folder = |kind| load().folder(kind).unwrap();
        let media = dir.path().join("media");
        let ours = saved::default_in(&media);
        fs::create_dir_all(&ours).unwrap();
        let choose = |chosen: &Path| {
            CHOSEN.replace(Some(chosen.into()));
            load().apply(Command::ChooseFolder(Media::Picture));
        };
        MEDIA.replace(Some(media.clone()));
        choose(dir.path());
        assert_eq!(folder(Media::Picture).path, dir.path());
        assert!(!folder(Media::Picture).default && folder(Media::Video).default);
        choose(&dir.path().join("away"));
        assert_eq!(folder(Media::Picture).path, dir.path());

        choose(&ours);
        let moved = dir.path().join("moved");
        MEDIA.replace(Some(moved.clone()));
        assert_eq!(folder(Media::Picture).path, saved::default_in(&moved));
    }

    #[test]
    fn only_a_new_installation_starts_at_login_and_is_asked_for_once() {
        const NEVER: [bool; 0] = [];
        let start = |path: &Path, new, installed| {
            INSTALLED.set(installed);
            let state = State::load(path.into(), System);
            state.started(new);
            (LOGIN.take(), state)
        };
        let dir = tempfile::tempdir().unwrap();
        let path = |name| dir.path().join(name);
        let (there, moved, decided) = (path("there"), path("moved"), path("decided"));
        assert_eq!(start(&there, false, true).0, NEVER, "an existing user");
        assert_eq!(start(&there, true, true).0, [true]);
        assert_eq!(start(&there, false, true).0, NEVER);

        assert_eq!(start(&moved, true, false).0, NEVER);
        assert_eq!(start(&moved, false, false).0, NEVER);
        assert_eq!(start(&moved, false, true).0, [true]);
        assert_eq!(start(&moved, false, true).0, NEVER);

        let (_, state) = start(&decided, true, false);
        state.apply(Command::Login(false));
        assert_eq!(LOGIN.take(), [false]);
        assert_eq!(start(&decided, false, true).0, NEVER);
    }

    #[test]
    fn a_preset_server_stays_when_an_update_does_not_know_it_and_never_replaces_another() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let start = |text: Value| {
            fs::write(&path, text.to_string()).unwrap();
            let mut settings = Settings::load(&path, Platform::Mac).unwrap();
            let changed = settings.preset(Some("https://shots.example.com"));
            settings.save(&path).unwrap();
            changed
        };
        let after = || State::load(path.clone(), System).server();
        assert!(start(json!({"checkUpdates": false})));
        assert!(
            matches!(after(), Choice::Own(server) if server.address == "https://shots.example.com" && server.max_expiry_days == 30)
        );

        let own = json!({"address": "https://own.test", "name": "Own", "maxFileBytes": 9, "maxExpiryDays": 90});
        assert!(!start(json!({"server": own})));
        assert_eq!(after().origin().as_deref(), Some("https://own.test"));
        assert!(!start(json!({"server": "unreadable"})));
        assert_eq!(after().origin(), None);
    }

    #[test]
    fn settings_of_a_newer_version_are_used_and_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let newer = r#"{"format":2,"retentionDays":7,"unknown":{}}"#;
        fs::write(&path, newer).unwrap();
        let told = std::panic::catch_unwind(|| State::load(path.clone(), System));
        assert!(told.is_err(), "the user is told");
        let mut settings = Settings::load(&path, Platform::Mac).unwrap();
        assert_eq!(settings.retention_days, 7);
        settings.retention_days = 9;
        settings.save(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    }

    #[test]
    fn the_server_decides_the_expiry_until_the_user_does() {
        let dir = tempfile::tempdir().unwrap();
        let state = State::load(dir.path().join("settings.json"), System);
        let server = |max_expiry_days| Server {
            address: "https://own.test".into(),
            key: "key".into(),
            name: "Own".into(),
            max_file_bytes: 9,
            max_expiry_days,
        };
        state.set_server(Some(server(90))).unwrap();
        assert_eq!(state.upload_expiry_days(), None);
        state.apply(Command::UploadExpiry(60));
        state.set_server(Some(server(90))).unwrap();
        assert_eq!(state.upload_expiry_days(), Some(60));
        state.set_server(Some(server(7))).unwrap();
        assert_eq!(state.upload_expiry_days(), Some(7));
    }

    #[test]
    fn settings_round_trip_and_recover_bad_fields_independently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::load(&path, Platform::Mac).unwrap();
        let mut keys = Keymap::new(Platform::Mac);
        keys.rebind(&ACTIONS[0], None).unwrap();
        settings.keys = Rc::new(keys);
        settings.retention_days = 7;
        settings.upload_expiry_days = Some(11);
        settings.recording.format = Format::Gif;
        settings.recording.frame_rate = 24;
        settings.recording.system_sound = true;
        settings.recording.microphone = Some("device-id".into());
        settings.recording.gif_max_width = 1280;
        settings.save(&path).unwrap();

        let loaded = Settings::load(&path, Platform::Mac).unwrap();
        assert_eq!(loaded.recording, settings.recording);
        assert!(loaded.keys.bindings(&ACTIONS[0]).is_empty());
        assert_eq!(loaded.retention_days, 7);
        assert_eq!(loaded.upload_expiry_days, Some(11));

        let mut broken: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        broken["futureSetting"] = json!(true);
        broken["keys"]["library.open"] = json!([123]);
        broken["retentionDays"] = json!("broken");
        broken["recording"]["frameRate"] = json!(23);
        broken["recording"]["gifMaxWidth"] = json!(100);
        broken["tools"] = json!({"tool":"crop"});
        fs::write(&path, serde_json::to_vec(&broken).unwrap()).unwrap();

        let loaded = Settings::load(&path, Platform::Mac).unwrap();
        assert_eq!(loaded.retention_days, *RETENTION_DAYS.end());
        assert!(loaded.keys.bindings(&ACTIONS[0]).is_empty());
        assert_eq!(loaded.recording, Recording::default());
        assert_eq!(loaded.tools, ToolSettings::default());

        fs::write(&path, b"{").unwrap();
        let loaded = Settings::load(&path, Platform::Mac).unwrap();
        assert_eq!(loaded.recording, Recording::default());
        assert_eq!(loaded.retention_days, *RETENTION_DAYS.end());
        assert!(!loaded.keys.bindings(&ACTIONS[0]).is_empty());
    }
}
