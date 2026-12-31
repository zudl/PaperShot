use crate::brand::{self, NAME, VERSION};
use crate::canvas::{Canvas, Font, Path, TextMeasure};
use crate::event::{Event, Key, View};
use crate::geometry::Rect;
use crate::keymap::{Action, Binding, Platform};
use crate::saved::Media;
use crate::surface::{Effect, Surface, TextField};
use crate::update::{Act, Step};
use crate::upload::server::{self, Choice};
use crate::upload::ways::Known;
use crate::widgets::{
    Button, Control, Dropdown, Face, NumberField, Scroll, Theme, Toggle, move_focus,
};

use super::{
    FRAME_RATES, Format, GIF_FRAME_RATES, GIF_WIDTHS, Quality, RETENTION_DAYS, Recording, Scale,
    Settings,
};

pub const SIZE: (f64, f64) = (560.0, 524.0);

const FORMATS: [Format; 2] = [Format::Mp4, Format::Gif];
const SCALES: [Scale; 4] = [
    Scale::Native,
    Scale::OneX,
    Scale::Height1080,
    Scale::Height720,
];
const QUALITIES: [Quality; 3] = [Quality::Low, Quality::Medium, Quality::High];
const HOTKEY_TOP: f64 = 108.0;
const HOTKEY_HEIGHT: f64 = 36.0;
const VISIBLE_HOTKEYS: usize = 10;
const FOLDERS_TOP: f64 = if brand::UPDATES.is_some() {
    316.0
} else {
    204.0
};
const FOLDER_HEIGHT: f64 = 38.0;

pub enum Command {
    /// Of what changes elsewhere: the window came to the front, its tab, something typed or not.
    Shown,
    Login(bool),
    AllowLogin,
    Retention(u16),
    CheckUpdates(bool),
    /// The shell does all but the check, then passes it on.
    Update(Act),
    ChooseFolder(Media),
    UploadExpiry(u16),
    Connect,
    CancelConnect,
    Disconnect,
    OpenWeb,
    CheckServer(String),
    DefaultServer,
    /// Of the user's own reserve addresses.
    Reserve(Vec<String>),
    ResetSettings,
    Recording(Recording),
    Listening(bool),
    Rebind(&'static Action, Option<Binding>),
    Reset(&'static Action),
    ResetAll,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Hotkeys,
    Recording,
    Account,
    Advanced,
}

#[derive(Clone, Default)]
pub enum Account {
    #[default]
    Disconnected,
    Connecting,
    Connected(String),
}

struct Shortcut {
    /// Of the list; the first of a group has its heading in the row above.
    row: usize,
    action: &'static Action,
    label: String,
    chord: Button,
    reset: Button,
}

/// One line of text, typed in a native field. What was typed stays shown after the field closes.
struct Entry {
    button: Button,
    text: String,
    typing: bool,
}

impl Entry {
    fn open<C>(&mut self, theme: &Theme, out: &mut Vec<Effect<C>>) {
        let rect = self.button.control.rect;
        self.typing = true;
        out.push(Effect::EditText(Some(TextField {
            rect: Rect::new(
                rect.x + theme.px(10.0),
                rect.y + theme.px(5.0),
                rect.width - theme.px(20.0),
                theme.px(18.0),
            ),
            text: self.text.clone(),
            font: Font {
                size: theme.px(13.0),
                bold: false,
            },
            color: theme.text,
            multiline: false,
        })));
        out.push(self.button.control.redraw());
    }

    /// `true`: Enter.
    fn event<C>(&mut self, event: &Event, theme: &Theme, out: &mut Vec<Effect<C>>) -> bool {
        let rect = self.button.control.rect;
        if self.typing {
            let entered = match event {
                Event::Text(text) => {
                    self.text.clone_from(text);
                    return false;
                }
                Event::KeyDown {
                    key: Key::Enter | Key::NumpadEnter,
                    ..
                } => true,
                Event::KeyDown {
                    key: Key::Escape | Key::Tab,
                    ..
                }
                | Event::Focus(false) => false,
                Event::PointerDown { at, .. } if !rect.contains(*at) => false,
                _ => return false,
            };
            self.typing = false;
            out.push(Effect::EditText(None));
            out.push(self.button.control.redraw());
            return entered;
        }
        if self.button.event(event, out) {
            self.open(theme, out);
        }
        false
    }

    fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme) {
        self.button.paint(canvas, theme);
        if self.typing {
            return;
        }
        let rect = self.button.control.rect;
        canvas.save();
        canvas.clip(&Path::rect(Rect::new(
            rect.x,
            rect.y,
            rect.width - theme.px(8.0),
            rect.height,
        )));
        let middle = rect.y + rect.height / 2.0;
        theme.text(
            canvas,
            &self.text,
            rect.x + theme.px(10.0),
            middle,
            theme.text,
        );
        canvas.restore();
    }
}

struct FolderRow {
    label: &'static str,
    kind: Media,
    path: String,
    room: Rect,
    hovered: bool,
    choose: Button,
}

impl FolderRow {
    fn new(label: &'static str, kind: Media) -> Self {
        Self {
            label,
            kind,
            path: String::new(),
            room: Rect::default(),
            hovered: false,
            choose: button("Choose…"),
        }
    }

    fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme) {
        let middle = self.room.y + self.room.height / 2.0;
        theme.text(canvas, self.label, theme.px(42.0), middle, theme.text);
        let path = shortened(&self.path, |path| {
            theme.measure(canvas, path).width <= self.room.width
        });
        theme.text(canvas, &path, self.room.x, middle, theme.secondary);
        self.choose.paint(canvas, theme);
    }

    /// The whole path, over the rows: in as many lines as it takes.
    fn paint_hint(&self, canvas: &mut dyn Canvas, theme: &Theme, surface: Rect) {
        let width = surface.width - theme.px(40.0);
        let mut rest: Vec<char> = self.path.chars().collect();
        let mut bar = self.room;
        while !rest.is_empty() {
            let fits = |count: &usize| {
                let line: String = rest[..*count].iter().collect();
                theme.measure(canvas, &line).width <= width
            };
            let mut count = (1..=rest.len()).rev().find(fits).unwrap_or(1);
            if count < rest.len() {
                let apart = |letter: &char| matches!(letter, '/' | '\\' | ' ');
                count = rest[..count]
                    .iter()
                    .rposition(apart)
                    .map_or(count, |at| at + 1);
            }
            let line: String = rest.drain(..count).collect();
            theme.hint(canvas, &line, self.room, bar, surface);
            bar.y += theme.px(Theme::HINT);
        }
    }
}

fn shortened(path: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(path) {
        return path.into();
    }
    let all: Vec<char> = path.chars().collect();
    let without = |kept: usize| {
        let (head, tail) = (kept / 2, all.len() - kept.div_ceil(2));
        let mut short: String = all[..head].iter().collect();
        short.push('…');
        short.extend(&all[tail..]);
        short
    };
    let kept = (0..all.len()).rev().map(without);
    kept.into_iter()
        .find(|short| fits(short))
        .unwrap_or_default()
}

type Choose = Box<dyn Fn(&mut Recording, usize)>;

enum Input {
    Toggle(Toggle, fn(&mut Recording, bool)),
    Choice(Dropdown, Choose),
    Number(NumberField, fn(&mut Recording, u16)),
}

struct RecordingRow {
    label: &'static str,
    gif: bool,
    input: Input,
}

impl RecordingRow {
    fn format(recording: &Recording) -> Self {
        Self::choice(
            "Format",
            ["MP4", "GIF"].map(String::from),
            index(&FORMATS, &recording.format),
            |r, chosen| r.format = FORMATS[chosen],
        )
    }

    fn system_sound(recording: &Recording) -> Self {
        Self::toggle("System sound", recording.system_sound, |r, on| {
            r.system_sound = on
        })
    }

    fn microphone(recording: &Recording, devices: &[(String, String)]) -> Self {
        let (mut ids, mut labels): (Vec<_>, Vec<_>) = devices.iter().cloned().unzip();
        let mut chosen = 0;
        if let Some(id) = &recording.microphone {
            chosen = if let Some(index) = ids.iter().position(|device| device == id) {
                index + 1
            } else {
                ids.push(id.clone());
                labels.push("Unavailable device".into());
                ids.len()
            };
        }
        Self::choice(
            "Microphone",
            std::iter::once("Off".into()).chain(labels),
            chosen,
            move |r, chosen| {
                r.microphone = chosen.checked_sub(1).map(|index| ids[index].clone());
            },
        )
    }

    fn choice(
        label: &'static str,
        labels: impl IntoIterator<Item = String>,
        chosen: usize,
        set: impl Fn(&mut Recording, usize) + 'static,
    ) -> Self {
        Self {
            label,
            gif: false,
            input: Input::Choice(
                Dropdown::new(labels.into_iter().collect(), chosen),
                Box::new(set),
            ),
        }
    }

    fn toggle(label: &'static str, on: bool, set: fn(&mut Recording, bool)) -> Self {
        let toggle = Toggle {
            on,
            ..Toggle::default()
        };
        Self {
            label,
            gif: false,
            input: Input::Toggle(toggle, set),
        }
    }

    fn gif_number(
        label: &'static str,
        value: u16,
        range: std::ops::RangeInclusive<u16>,
        set: fn(&mut Recording, u16),
    ) -> Self {
        Self {
            label,
            gif: true,
            input: Input::Number(NumberField::new(value, range), set),
        }
    }

    fn control(&mut self) -> &mut Control {
        match &mut self.input {
            Input::Toggle(toggle, _) => &mut toggle.control,
            Input::Choice(choice, _) => &mut choice.control,
            Input::Number(number, _) => number.control(),
        }
    }

    fn paint(&mut self, canvas: &mut dyn Canvas, theme: &Theme) {
        match &mut self.input {
            Input::Toggle(toggle, _) => toggle.paint(canvas, theme),
            Input::Choice(choice, _) => choice.paint(canvas, theme),
            Input::Number(number, _) => number.paint(canvas, theme),
        }
    }

    fn event<C>(
        &mut self,
        event: &Event,
        theme: &Theme,
        recording: &mut Recording,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Result<(), String>> {
        match &mut self.input {
            Input::Toggle(toggle, set) => toggle.event(event, out).then(|| {
                set(recording, toggle.on);
                Ok(())
            }),
            Input::Choice(choice, set) => choice.event(event, out).then(|| {
                set(recording, choice.chosen);
                Ok(())
            }),
            Input::Number(number, set) => number.event(event, theme, out).map(|result| {
                result.map(|value| {
                    set(recording, value);
                    number.value = value;
                })
            }),
        }
    }
}

pub struct Window {
    theme: Theme,
    bounds: Rect,
    tabs: [Button; 5],
    tab: Tab,
    login: Toggle,
    login_note: String,
    login_waits: bool,
    allow_login: Button,
    updates: Toggle,
    step: Step,
    update: Button,
    retention: NumberField,
    retention_note: String,
    folders: [FolderRow; 2],
    account: Account,
    account_note: String,
    account_button: Button,
    open_web: Button,
    upload_expiry: NumberField,
    max_expiry_days: u16,
    /// In use, with its limits when it is not the built-in one.
    server: (String, String),
    /// Of the last check, until the server changes.
    server_note: Option<Result<(), String>>,
    address: Entry,
    reserve: Entry,
    reserve_note: Option<&'static str>,
    ways: Known,
    check: Button,
    default_server: Button,
    own_server: bool,
    /// Without a valid one there is nothing to connect to.
    lacks_server: bool,
    broken: bool,
    awaited: bool,
    checking: bool,
    reset_settings: Button,
    platform: Platform,
    recording: Recording,
    devices: Vec<(String, String)>,
    recording_rows: Vec<RecordingRow>,
    shortcuts: Vec<Shortcut>,
    first_row: usize,
    scroll: Scroll,
    reset_all: Button,
    listening: Option<&'static Action>,
    error: String,
}

impl Window {
    pub fn new(settings: &Settings, devices: Vec<(String, String)>) -> Self {
        let mut shortcuts: Vec<Shortcut> = Vec::new();
        for (action, _) in settings.keys.rows() {
            let row = match shortcuts.last() {
                Some(above) if above.action.group == action.group => above.row + 1,
                Some(above) => above.row + 2,
                None => 1,
            };
            shortcuts.push(Shortcut {
                row,
                action,
                label: String::new(),
                chord: button(""),
                reset: button("Reset"),
            });
        }
        let mut window = Self {
            theme: Theme::new(View::default()),
            bounds: Rect::default(),
            tabs: ["General", "Hotkeys", "Recording", "Account", "Advanced"]
                .map(|label| Button::new(Face::Quiet(label.into()))),
            tab: Tab::General,
            login: Toggle::default(),
            login_note: String::new(),
            login_waits: false,
            allow_login: button("Open Login Items"),
            updates: Toggle::default(),
            step: Step::default(),
            update: button(""),
            retention: NumberField::new(settings.retention_days, RETENTION_DAYS),
            retention_note: "Older ones are cleaned up, except Keep Local.".into(),
            folders: [
                FolderRow::new("Save pictures to", Media::Picture),
                FolderRow::new("Save videos to", Media::Video),
            ],
            account: Account::Disconnected,
            account_note: String::new(),
            account_button: button("Connect"),
            open_web: button("Open Web"),
            upload_expiry: NumberField::new(0, 1..=1),
            max_expiry_days: 0,
            server: Default::default(),
            server_note: None,
            address: Entry {
                button: button(""),
                text: String::new(),
                typing: false,
            },
            reserve: Entry {
                button: button(""),
                text: String::new(),
                typing: false,
            },
            reserve_note: None,
            ways: Known::default(),
            check: button("Check"),
            default_server: button(if brand::SERVER.is_some() {
                "Use Default"
            } else {
                "Remove"
            }),
            own_server: false,
            lacks_server: false,
            broken: false,
            awaited: false,
            checking: false,
            reset_settings: button("Reset…"),
            platform: settings.keys.platform,
            recording: settings.recording.clone(),
            devices,
            recording_rows: Vec::new(),
            shortcuts,
            first_row: 0,
            scroll: Scroll::default(),
            reset_all: button("Reset All"),
            listening: None,
            error: String::new(),
        };
        window.recording_rows = window.fields();
        window.show_server(settings);
        window
    }

    pub fn set_shortcuts(
        &mut self,
        mut describe: impl FnMut(&Action) -> (String, bool),
    ) -> Vec<Effect<Command>> {
        for shortcut in &mut self.shortcuts {
            let (label, modified) = describe(shortcut.action);
            shortcut.label = label;
            shortcut.reset.control.enabled = modified;
        }
        self.layout();
        vec![Effect::Redraw(self.bounds)]
    }

    pub fn set_login(&mut self, on: bool, note: String, waits: bool) {
        self.login_waits = waits;
        self.login.on = on;
        self.login_note = note;
    }

    pub fn set_updates(&mut self, on: bool) {
        self.updates.on = on;
    }

    pub fn set_step(&mut self, step: Step) -> Vec<Effect<Command>> {
        if self.step == step {
            return Vec::new();
        }
        let title = step.button.to_owned();
        self.update.face = match step.ready {
            true => Face::Primary(title),
            false => Face::Plain(title),
        };
        self.update.control.enabled = step.act.is_some();
        self.step = step;
        match self.tab {
            Tab::General => vec![Effect::Redraw(self.bounds)],
            _ => Vec::new(),
        }
    }

    pub fn set_folders(&mut self, paths: [String; 2]) {
        for (row, path) in self.folders.iter_mut().zip(paths) {
            row.path = path;
        }
    }

    pub fn open_general(&mut self) -> Vec<Effect<Command>> {
        self.tab = Tab::General;
        self.error.clear();
        self.layout();
        vec![Effect::Redraw(self.bounds)]
    }

    pub fn set_ways(&mut self, ways: Known) {
        if !self.reserve.typing && self.reserve_note.is_none() {
            self.reserve.text = hosts(&ways.own);
        }
        self.ways = ways;
    }

    pub fn set_account(&mut self, account: Account, note: String) -> Vec<Effect<Command>> {
        self.account = account;
        self.account_note = note;
        self.label_account();
        vec![Effect::Redraw(self.bounds)]
    }

    fn label_account(&mut self) {
        let label = match &self.account {
            Account::Disconnected if self.lacks_server => "Enter Address",
            Account::Disconnected => "Connect",
            Account::Connecting => "Cancel",
            Account::Connected(_) => "Disconnect",
        };
        self.account_button.face = Face::Plain(label.into());
    }

    pub fn open_account(&mut self) -> Vec<Effect<Command>> {
        self.tab = Tab::Account;
        self.error.clear();
        self.layout();
        vec![Effect::Redraw(self.bounds)]
    }

    /// An upload waits for the address: the cursor is in it.
    pub fn open_server(&mut self) -> Vec<Effect<Command>> {
        self.tab = Tab::Advanced;
        self.error.clear();
        self.awaited = true;
        self.layout();
        let mut out = vec![Effect::Redraw(self.bounds)];
        self.type_address(&mut out);
        out
    }

    fn type_address(&mut self, out: &mut Vec<Effect<Command>>) {
        let shown = self.tab == Tab::Advanced;
        if shown && !self.address.typing && self.address.button.control.enabled {
            self.address.open(&self.theme, out);
        }
    }

    pub fn applied(
        &mut self,
        settings: &Settings,
        result: Result<(), String>,
    ) -> Vec<Effect<Command>> {
        // Not saved, or changed in the recording bar.
        if self.recording != settings.recording {
            self.recording = settings.recording.clone();
            self.recording_rows = self.fields();
            self.layout();
        }
        self.retention.value = settings.retention_days;
        self.show_server(settings);
        self.layout();
        self.error = result.err().unwrap_or_default();
        vec![Effect::Redraw(self.bounds)]
    }

    fn show_server(&mut self, settings: &Settings) {
        let limit = settings.max_expiry_days();
        if self.max_expiry_days != limit {
            self.max_expiry_days = limit;
            self.upload_expiry = NumberField::new(0, 1..=limit);
        }
        self.upload_expiry.unset = settings.upload_expiry_days.is_none();
        self.upload_expiry.value = settings.upload_expiry_days.unwrap_or_default();
        let forced = server::forced().is_some();
        let origin = settings.server.origin();
        self.broken = matches!(settings.server, Choice::Broken(_)) && !forced;
        self.lacks_server = origin.is_none();
        self.awaited &= self.lacks_server;
        self.open_web.control.enabled = !self.lacks_server;
        self.label_account();
        let (address, about) = match &settings.server {
            _ if forced => (String::new(), "Set by PAPERSHOT_BASE_URL.".into()),
            Choice::BuiltIn if brand::SERVER.is_some() => {
                (String::new(), format!("Default {NAME} server."))
            }
            Choice::BuiltIn => (
                String::new(),
                "Enter a server address to enable uploads.".into(),
            ),
            Choice::Own(server) if server.max_file_bytes == 0 => {
                (String::new(), format!("{} server.", server.name))
            }
            Choice::Own(server) => {
                let limits = format!(
                    "{} · files up to {} · links up to {} days",
                    server.name,
                    bytes(server.max_file_bytes),
                    server.max_expiry_days
                );
                (String::new(), limits)
            }
            Choice::Broken(value) => {
                let saved = value.get("address").and_then(|saved| saved.as_str());
                (
                    saved.unwrap_or_default().into(),
                    "The saved address is invalid. Enter it again.".into(),
                )
            }
        };
        let address = origin.unwrap_or(address);
        if self.server.0 != address {
            self.address.text.clone_from(&address);
            self.server_note = None;
        }
        self.server = (address, about);
        for button in [&mut self.address.button, &mut self.check] {
            button.control.enabled = !forced && !self.checking;
        }
        // The built-in one with its limits, after a check, is not another one.
        let own = match &settings.server {
            Choice::BuiltIn => false,
            Choice::Own(server) => !server::is_default(&server.address),
            Choice::Broken(_) => true,
        };
        self.default_server.control.enabled = !forced && own;
        self.reserve.button.control.enabled = !self.lacks_server;
        self.own_server = own || forced;
    }

    /// `None`: it is being asked.
    pub fn set_checked(&mut self, result: Option<Result<(), String>>) -> Vec<Effect<Command>> {
        // The answer is for the address that is shown.
        self.checking = result.is_none();
        for button in [&mut self.address.button, &mut self.check] {
            button.control.enabled = !self.checking && server::forced().is_none();
        }
        self.server_note = result;
        let mut out = vec![Effect::Redraw(self.bounds)];
        if self.awaited && matches!(self.server_note, Some(Err(_))) {
            self.type_address(&mut out);
        }
        out
    }

    fn paint_advanced(&mut self, canvas: &mut dyn Canvas, theme: Theme) {
        let line = |canvas: &mut dyn Canvas, text: &str, y, color| {
            theme.text(canvas, text, theme.px(42.0), theme.px(y), color)
        };
        panel(canvas, &theme, 24.0, 72.0, 512.0, 210.0);
        panel(canvas, &theme, 24.0, 292.0, 512.0, 62.0);
        line(canvas, "Server", 98.0, theme.text);
        self.address.paint(canvas, &theme);
        self.check.paint(canvas, &theme);
        let typed = self.address.typing || self.address.text != self.server.0;
        let (note, ink) = match &self.server_note {
            _ if self.checking => ("Checking server…", theme.secondary),
            Some(Err(why)) => (why.as_str(), theme.failure()),
            _ if self.awaited => (
                "Enter your server address. Your upload will continue afterward.",
                theme.text,
            ),
            _ if typed => (
                "Click Check to verify and use this server.",
                theme.secondary,
            ),
            _ if self.broken => (self.server.1.as_str(), theme.failure()),
            _ => (self.server.1.as_str(), theme.secondary),
        };
        line(canvas, note, 128.0, ink);
        if self.address.text.trim_start().starts_with("http://") {
            let warning = "Unencrypted connection: uploads can be read on the network.";
            line(canvas, warning, 148.0, theme.failure());
        }
        let stays = "Existing files and links stay on their original server.";
        line(canvas, stays, 256.0, theme.secondary);
        self.paint_reserve(canvas, &theme);
        self.default_server.paint(canvas, &theme);
        line(canvas, "Reset all settings", 314.0, theme.text);
        line(
            canvas,
            "Captures and accounts are kept.",
            333.0,
            theme.secondary,
        );
        self.reset_settings.paint(canvas, &theme);
    }

    fn paint_reserve(&self, canvas: &mut dyn Canvas, theme: &Theme) {
        let line = |canvas: &mut dyn Canvas, text: &str, y, color| {
            theme.text(canvas, text, theme.px(42.0), theme.px(y), color)
        };
        line(canvas, "Backup addresses", 178.0, theme.text);
        self.reserve.paint(canvas, theme);
        let Known { listed, own, .. } = &self.ways;
        let (note, ink) = match self.reserve_note {
            Some(why) => (why.into(), theme.failure()),
            None if listed.is_empty() => (
                "Used if the main address is unreachable. Separate with commas.".into(),
                theme.secondary,
            ),
            None => (
                format!("From the server: {}", hosts(listed)),
                theme.secondary,
            ),
        };
        let note = shortened(&note, |note| {
            theme.measure(canvas, note).width <= theme.px(470.0)
        });
        line(canvas, &note, 208.0, ink);
        if let Some(via) = &self.ways.via {
            let now = format!("Currently using: {}", server::host(via));
            line(canvas, &now, 228.0, theme.text);
        } else if !own.is_empty() && self.ways.key.is_empty() {
            let later = "Not active until the server has been verified once.";
            line(canvas, later, 228.0, theme.secondary);
        }
    }

    fn reserve_entered(&mut self, out: &mut Vec<Effect<Command>>) {
        let typed = self.reserve.text.split([',', ';', ' ', '\n', '\t']);
        let own = typed.filter(|part| !part.is_empty()).map(|part| {
            let address = server::address(part)?;
            let is_safe = address.starts_with("https:");
            is_safe.then_some(address).ok_or("Use https://.")
        });
        match own.collect::<Result<Vec<_>, _>>() {
            Ok(own) => {
                self.reserve_note = None;
                self.reserve.text = hosts(&own);
                if own != self.ways.own {
                    out.push(Effect::Command(Command::Reserve(own)));
                }
            }
            Err(why) => self.reserve_note = Some(why),
        }
        out.push(Effect::Redraw(self.bounds));
    }

    pub fn unconfirmed(&self) -> bool {
        if self.reserve.typing || self.reserve_note.is_some() {
            return true;
        }
        let address = self.address.typing || self.address.text != self.server.0;
        address || self.checking || self.editing_number()
    }

    fn editing_number(&self) -> bool {
        match self.tab {
            Tab::General => self.retention.editing(),
            Tab::Recording => self
                .recording_rows
                .iter()
                .any(|row| matches!(&row.input, Input::Number(number, _) if number.editing())),
            Tab::Hotkeys => false,
            Tab::Account => self.upload_expiry.editing(),
            Tab::Advanced => false,
        }
    }

    fn fields(&self) -> Vec<RecordingRow> {
        let r = &self.recording;
        let mut rows = vec![
            RecordingRow::format(r),
            RecordingRow::choice(
                "Frame rate",
                FRAME_RATES.map(|fps| fps.to_string()),
                index(&FRAME_RATES, &r.frame_rate),
                |r, chosen| r.frame_rate = FRAME_RATES[chosen],
            ),
            RecordingRow::choice(
                "Scale",
                ["Native", "1×", "Max height 1080", "Max height 720"].map(String::from),
                index(&SCALES, &r.scale),
                |r, chosen| r.scale = SCALES[chosen],
            ),
            RecordingRow::choice(
                "Quality",
                ["Smaller files", "Balanced", "Best"].map(String::from),
                index(&QUALITIES, &r.quality),
                |r, chosen| r.quality = QUALITIES[chosen],
            ),
            RecordingRow::system_sound(r),
            RecordingRow::microphone(r, &self.devices),
            RecordingRow::toggle("Show cursor", r.cursor, |r, on| r.cursor = on),
            RecordingRow::toggle("Highlight clicks", r.click_highlight, |r, on| {
                r.click_highlight = on
            }),
            RecordingRow::gif_number(
                "GIF frame rate",
                u16::from(r.gif_frame_rate),
                u16::from(*GIF_FRAME_RATES.start())..=u16::from(*GIF_FRAME_RATES.end()),
                |r, fps| r.gif_frame_rate = u8::try_from(fps).expect("GIF frame rate"),
            ),
            RecordingRow::gif_number(
                "GIF max width (px)",
                r.gif_max_width,
                GIF_WIDTHS,
                |r, width| r.gif_max_width = width,
            ),
        ];
        // Nothing shows them there.
        rows.retain(|row| self.platform != Platform::Linux || row.label != "Highlight clicks");
        rows
    }

    fn layout(&mut self) {
        let theme = self.theme;
        let px = |n| theme.px(n);
        let rect = |x, y, w, h| Rect::new(px(x), px(y), px(w), px(h));
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            tab.control.rect = rect(25.0 + index as f64 * 102.0, 14.0, 102.0, 26.0);
            tab.selected = index == self.tab as usize;
        }
        self.login.control.rect = rect(476.0, 88.0, 36.0, 20.0);
        self.allow_login.control.rect = rect(332.0, 84.0, 132.0, 28.0);
        self.retention.control().rect = rect(428.0, 142.0, 84.0, 28.0);
        self.update.control.rect = rect(372.0, 212.0, 140.0, 28.0);
        self.updates.control.rect = rect(476.0, 274.0, 36.0, 20.0);
        for (index, row) in self.folders.iter_mut().enumerate() {
            let y = FOLDERS_TOP + 12.0 + index as f64 * FOLDER_HEIGHT;
            row.room = rect(158.0, y, 232.0, 28.0);
            row.choose.control.rect = rect(400.0, y, 112.0, 28.0);
        }
        self.account_button.control.rect = rect(400.0, 84.0, 112.0, 28.0);
        self.upload_expiry.control().rect = rect(428.0, 162.0, 84.0, 28.0);
        self.open_web.control.rect = rect(400.0, 214.0, 112.0, 28.0);
        self.address.button.control.rect = rect(100.0, 84.0, 292.0, 28.0);
        self.check.control.rect = rect(400.0, 84.0, 112.0, 28.0);
        self.reserve.button.control.rect = rect(170.0, 164.0, 342.0, 28.0);
        self.default_server.control.rect = rect(400.0, 242.0, 112.0, 28.0);
        self.reset_settings.control.rect = rect(400.0, 309.0, 112.0, 28.0);
        for (index, row) in self.recording_rows.iter_mut().enumerate() {
            let y = recording_row_y(index, row.gif);
            let bounds = match row.input {
                Input::Toggle(..) => rect(476.0, y + 4.0, 36.0, 20.0),
                Input::Choice(..) => rect(332.0, y, 180.0, 28.0),
                Input::Number(..) => rect(428.0, y, 84.0, 28.0),
            };
            row.control().rect = bounds;
        }
        self.reset_all.control.rect = rect(448.0, 66.0, 88.0, 28.0);
        let listening = self.listening;
        let first = self.first_row;
        for shortcut in visible(&mut self.shortcuts, first) {
            let y = HOTKEY_TOP + HOTKEY_HEIGHT * (shortcut.row - first) as f64;
            shortcut.chord.control.rect = rect(320.0, y + 4.0, 143.0, 28.0);
            shortcut.reset.control.rect = rect(471.0, y + 4.0, 52.0, 28.0);
            let listening = listening.is_some_and(|action| action.id == shortcut.action.id);
            shortcut.chord.face = Face::Plain(if listening {
                "Press shortcut…".into()
            } else {
                shortcut.label.clone()
            });
            shortcut.chord.selected = listening;
        }
    }

    fn row_count(&self) -> usize {
        self.shortcuts.last().map_or(0, |last| last.row + 1)
    }

    fn cancel_listening(&mut self, out: &mut Vec<Effect<Command>>) {
        if self.listening.take().is_some() {
            self.layout();
            out.push(Effect::Command(Command::Listening(false)));
            out.push(Effect::Redraw(self.bounds));
        }
    }

    fn scroll(&mut self, event: &Event) -> bool {
        let height = self.theme.px(HOTKEY_HEIGHT);
        let view = height * VISIBLE_HOTKEYS as f64;
        let content = height * self.row_count() as f64;
        let top = self.theme.px(HOTKEY_TOP);
        let next = match *event {
            Event::Scroll { at, delta, .. } if at.y >= top && at.y < top + view => {
                self.scroll.offset() - delta.y
            }
            Event::KeyDown {
                key: Key::PageDown, ..
            } => self.first_row as f64 * height + view,
            Event::KeyDown {
                key: Key::PageUp, ..
            } => self.first_row as f64 * height - view,
            _ => return false,
        };
        self.scroll.set(next, content, view);
        let first = (self.scroll.offset() / height).round() as usize;
        if first != self.first_row {
            self.first_row = first;
            self.layout();
            return true;
        }
        false
    }

    fn paint_hotkeys(&mut self, canvas: &mut dyn Canvas, theme: Theme) {
        self.reset_all.paint(canvas, &theme);
        let count = self.row_count();
        let first = self.first_row;
        let rows = first..first + VISIBLE_HOTKEYS;
        let mut group = "";
        for shortcut in &self.shortcuts {
            let heading = shortcut.row - 1;
            if shortcut.action.group != group && rows.contains(&heading) {
                let y = HOTKEY_TOP + HOTKEY_HEIGHT * (heading - first) as f64;
                let middle = theme.px(y + 20.0);
                theme.text(
                    canvas,
                    shortcut.action.group,
                    theme.px(24.0),
                    middle,
                    theme.secondary,
                );
            }
            group = shortcut.action.group;
        }
        for shortcut in visible(&mut self.shortcuts, first) {
            let y = shortcut.chord.control.rect.y;
            panel(canvas, &theme, 24.0, y / theme.scale - 2.0, 512.0, 32.0);
            theme.text(
                canvas,
                shortcut.action.title,
                theme.px(36.0),
                y + theme.px(14.0),
                theme.text,
            );
            canvas.save();
            canvas.clip(&Path::rect(
                shortcut.chord.control.rect.inset(-theme.px(4.0)),
            ));
            shortcut.chord.paint(canvas, &theme);
            canvas.restore();
            shortcut.reset.paint(canvas, &theme);
        }
        let height = theme.px(HOTKEY_HEIGHT);
        self.scroll.paint(
            canvas,
            &theme,
            Rect::new(
                theme.px(541.0),
                theme.px(HOTKEY_TOP),
                theme.px(3.0),
                height * VISIBLE_HOTKEYS as f64,
            ),
            height * count as f64,
        );
    }
}

impl Surface for Window {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let theme = self.theme;
        canvas.fill(&Path::rect(self.bounds), theme.background);
        theme.bar(
            canvas,
            Rect {
                height: theme.px(54.0),
                ..self.bounds
            },
        );
        theme.group(
            canvas,
            crate::document::union(self.tabs[0].control.rect, self.tabs[4].control.rect),
        );
        for tab in &self.tabs {
            tab.paint(canvas, &theme);
        }
        let line = |canvas: &mut dyn Canvas, text: &str, x, y, color| {
            theme.text(canvas, text, theme.px(x), theme.px(y), color)
        };
        match self.tab {
            Tab::General => {
                panel(canvas, &theme, 24.0, 72.0, 512.0, 122.0);
                line(canvas, "Start at login", 42.0, 98.0, theme.text);
                line(canvas, &self.login_note, 42.0, 118.0, theme.secondary);
                line(
                    canvas,
                    "Keep local captures (days)",
                    42.0,
                    151.0,
                    theme.text,
                );
                line(canvas, &self.retention_note, 42.0, 171.0, theme.secondary);
                self.login.paint(canvas, &theme);
                if self.login_waits {
                    self.allow_login.paint(canvas, &theme);
                }
                self.retention.paint(canvas, &theme);
                if brand::UPDATES.is_some() {
                    panel(canvas, &theme, 24.0, 204.0, 512.0, 102.0);
                    line(canvas, &self.step.title, 42.0, 226.0, theme.text);
                    let state = shortened(&self.step.line, |text| {
                        theme.measure(canvas, text).width <= theme.px(470.0)
                    });
                    line(canvas, &state, 42.0, 250.0, theme.secondary);
                    line(canvas, "Check once a day", 42.0, 284.0, theme.text);
                    self.update.paint(canvas, &theme);
                    self.updates.paint(canvas, &theme);
                }
                let height = 2.0 * FOLDER_HEIGHT + 44.0;
                panel(canvas, &theme, 24.0, FOLDERS_TOP, 512.0, height);
                for row in &self.folders {
                    row.paint(canvas, &theme);
                }
                line(
                    canvas,
                    "Used only by Save. The Library has every capture. GIFs save with videos.",
                    42.0,
                    FOLDERS_TOP + 2.0 * FOLDER_HEIGHT + 24.0,
                    theme.secondary,
                );
            }
            Tab::Hotkeys => self.paint_hotkeys(canvas, theme),
            Tab::Advanced => self.paint_advanced(canvas, theme),
            Tab::Account => {
                panel(canvas, &theme, 24.0, 72.0, 512.0, 68.0);
                panel(canvas, &theme, 24.0, 150.0, 512.0, 104.0);
                let status = match &self.account {
                    Account::Disconnected => "Disconnected",
                    Account::Connecting => "Finish connecting in your browser",
                    Account::Connected(email) => email,
                };
                canvas.save();
                canvas.clip(&Path::rect(Rect::new(
                    theme.px(42.0),
                    theme.px(83.0),
                    theme.px(345.0),
                    theme.px(30.0),
                )));
                let server = server::host(&self.server.0);
                let own = format!("{status} · {server}");
                let status = match self.own_server {
                    _ if self.lacks_server => "No server yet",
                    true => &own,
                    false => status,
                };
                theme.text(canvas, status, theme.px(42.0), theme.px(98.0), theme.text);
                canvas.restore();
                line(canvas, &self.account_note, 42.0, 122.0, theme.secondary);
                line(canvas, "Link expiry (days)", 42.0, 176.0, theme.text);
                line(
                    canvas,
                    "Manage uploads and devices",
                    42.0,
                    228.0,
                    theme.text,
                );
                self.account_button.paint(canvas, &theme);
                self.upload_expiry.paint(canvas, &theme);
                self.open_web.paint(canvas, &theme);
            }
            Tab::Recording => {
                let rows = self.recording_rows.iter().filter(|row| !row.gif).count();
                let height = 8.0 + 34.0 * rows as f64;
                panel(canvas, &theme, 24.0, 61.0, 512.0, height);
                panel(canvas, &theme, 24.0, 67.0 + height, 512.0, 74.0);
                for (i, row) in self.recording_rows.iter_mut().enumerate() {
                    line(
                        canvas,
                        row.label,
                        42.0,
                        recording_row_y(i, row.gif) + 14.0,
                        theme.text,
                    );
                    row.paint(canvas, &theme);
                }
            }
        }
        if self.editing_number() {
            let save_hint = if self.platform == Platform::Mac {
                "Press Return to save."
            } else {
                "Press Enter to save."
            };
            line(canvas, save_hint, 24.0, 508.0, theme.secondary);
        } else if !self.error.is_empty() {
            let ink = theme.failure();
            canvas.save();
            canvas.clip(&Path::rect(Rect::new(
                theme.px(24.0),
                theme.px(493.0),
                theme.px(512.0),
                theme.px(31.0),
            )));
            line(canvas, &self.error, 24.0, 508.0, ink);
            canvas.restore();
        } else if self.tab == Tab::Hotkeys {
            let hint = if self.listening.is_some() {
                if self.platform == Platform::Mac {
                    "Esc cancels · Delete clears"
                } else {
                    "Esc cancels · Backspace clears"
                }
            } else {
                "Select a shortcut to change it."
            };
            line(canvas, hint, 24.0, 508.0, theme.secondary);
        } else if self.tab == Tab::Recording && self.recording.format == Format::Mp4 {
            line(
                canvas,
                size_hint(self.recording.quality),
                24.0,
                508.0,
                theme.secondary,
            );
        } else if self.tab == Tab::General {
            let version = format!("{NAME} {VERSION}");
            line(canvas, &version, 24.0, 508.0, theme.secondary);
        }
        let hovered = self.folders.iter().find(|row| row.hovered);
        if let Some(row) = hovered.filter(|_| self.tab == Tab::General) {
            row.paint_hint(canvas, &theme, self.bounds);
        }
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let before = self.unconfirmed();
        let mut out = self.handle(event);
        if self.unconfirmed() != before {
            out.push(Effect::Command(Command::Shown));
        }
        out
    }
}

impl Window {
    fn handle(&mut self, event: &Event) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        if let Event::View(view) = *event {
            self.theme = Theme::new(view);
            self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
            self.layout();
        }
        if let Some(action) = self.listening {
            match *event {
                Event::KeyDown {
                    key: Key::Escape,
                    repeat: false,
                    ..
                }
                | Event::Focus(false) => {
                    self.cancel_listening(&mut out);
                    return out;
                }
                Event::KeyDown {
                    key,
                    modifiers,
                    repeat: false,
                    ..
                } => {
                    self.listening = None;
                    self.layout();
                    let binding = (key != Key::Backspace).then_some(Binding { key, modifiers });
                    out.push(Effect::Command(Command::Rebind(action, binding)));
                    out.push(Effect::Redraw(self.bounds));
                    return out;
                }
                Event::PointerDown { .. } => self.cancel_listening(&mut out),
                _ => {}
            }
        }
        // The user was away to copy the address.
        if self.awaited && matches!(event, Event::Focus(true)) {
            self.type_address(&mut out);
        }
        if matches!(event, Event::Focus(true)) {
            out.push(Effect::Command(Command::Shown));
        }
        let editing = self.editing_number();
        let mut controls: Vec<_> = self
            .tabs
            .iter_mut()
            .map(|button| &mut button.control)
            .collect();
        match self.tab {
            Tab::General => {
                if self.login_waits {
                    controls.push(&mut self.allow_login.control);
                }
                controls.extend([&mut self.login.control, self.retention.control()]);
                if brand::UPDATES.is_some() {
                    controls.extend([&mut self.update.control, &mut self.updates.control]);
                }
                let rows = self.folders.iter_mut();
                controls.extend(rows.map(|row| &mut row.choose.control));
            }
            Tab::Account => controls.extend([
                &mut self.account_button.control,
                self.upload_expiry.control(),
                &mut self.open_web.control,
            ]),
            Tab::Advanced => controls.extend([
                &mut self.address.button.control,
                &mut self.check.control,
                &mut self.reserve.button.control,
                &mut self.default_server.control,
                &mut self.reset_settings.control,
            ]),
            Tab::Hotkeys => {
                controls.push(&mut self.reset_all.control);
                controls.extend(
                    visible(&mut self.shortcuts, self.first_row)
                        .flat_map(|row| [&mut row.chord.control, &mut row.reset.control]),
                );
            }
            Tab::Recording => {
                controls.extend(self.recording_rows.iter_mut().map(RecordingRow::control))
            }
        }
        if !editing && !self.address.typing && !self.reserve.typing {
            move_focus(event, &mut controls, &mut out);
            if matches!(
                event,
                Event::KeyDown {
                    key: Key::Escape,
                    repeat: false,
                    ..
                }
            ) {
                return vec![Effect::Close];
            }
        }
        let tabs = [
            Tab::General,
            Tab::Hotkeys,
            Tab::Recording,
            Tab::Account,
            Tab::Advanced,
        ];
        for (button, tab) in self.tabs.iter_mut().zip(tabs) {
            if button.event(event, &mut out) {
                self.tab = tab;
                self.error.clear();
                self.layout();
                out.push(Effect::Redraw(self.bounds));
                if matches!(tab, Tab::General | Tab::Advanced) {
                    out.push(Effect::Command(Command::Shown));
                }
                return out;
            }
        }
        match self.tab {
            Tab::General => {
                if self.login_waits && self.allow_login.event(event, &mut out) {
                    out.push(Effect::Command(Command::AllowLogin));
                }
                if self.login.event(event, &mut out) {
                    out.push(Effect::Command(Command::Login(self.login.on)));
                }
                if brand::UPDATES.is_some() {
                    if self.updates.event(event, &mut out) {
                        out.push(Effect::Command(Command::CheckUpdates(self.updates.on)));
                    }
                    if self.update.event(event, &mut out)
                        && let Some(act) = self.step.act
                    {
                        out.push(Effect::Command(Command::Update(act)));
                    }
                }
                for row in &mut self.folders {
                    if row.choose.event(event, &mut out) {
                        out.push(Effect::Command(Command::ChooseFolder(row.kind)));
                    }
                    let hovered = match *event {
                        Event::PointerMove { at, .. } => row.room.contains(at),
                        Event::PointerLeave => false,
                        _ => continue,
                    };
                    if std::mem::replace(&mut row.hovered, hovered) != hovered {
                        out.push(Effect::Redraw(self.bounds));
                    }
                }
                if let Some(result) = self.retention.event(event, &self.theme, &mut out) {
                    match result {
                        Ok(days) => out.push(Effect::Command(Command::Retention(days))),
                        Err(error) => {
                            self.error = error;
                            out.push(Effect::Redraw(self.bounds));
                        }
                    }
                }
            }
            Tab::Account => {
                if self.account_button.event(event, &mut out) {
                    let command = match &self.account {
                        Account::Disconnected if self.lacks_server => {
                            self.tab = Tab::Advanced;
                            self.layout();
                            self.type_address(&mut out);
                            out.push(Effect::Redraw(self.bounds));
                            return out;
                        }
                        Account::Disconnected => Command::Connect,
                        Account::Connecting => Command::CancelConnect,
                        Account::Connected(_) => Command::Disconnect,
                    };
                    out.push(Effect::Command(command));
                }
                if self.open_web.event(event, &mut out) {
                    out.push(Effect::Command(Command::OpenWeb));
                }
                if let Some(result) = self.upload_expiry.event(event, &self.theme, &mut out) {
                    match result {
                        Ok(days) => out.push(Effect::Command(Command::UploadExpiry(days))),
                        Err(error) => {
                            self.error = error;
                            out.push(Effect::Redraw(self.bounds));
                        }
                    }
                }
            }
            Tab::Advanced => {
                let entered = self.address.event(event, &self.theme, &mut out);
                if self.check.event(event, &mut out) || entered && self.check.control.enabled {
                    out.push(Effect::Command(Command::CheckServer(
                        self.address.text.clone(),
                    )));
                }
                let typing = self.reserve.typing;
                self.reserve.event(event, &self.theme, &mut out);
                if typing && !self.reserve.typing {
                    self.reserve_entered(&mut out);
                }
                if self.default_server.event(event, &mut out) {
                    out.push(Effect::Command(Command::DefaultServer));
                }
                if self.reset_settings.event(event, &mut out) {
                    out.push(Effect::Command(Command::ResetSettings));
                }
                if self.address.typing && matches!(event, Event::Text(_)) || entered {
                    self.server_note = None;
                    out.push(Effect::Redraw(self.bounds));
                }
            }
            Tab::Hotkeys => {
                if self.listening.is_none() && self.scroll(event) {
                    out.push(Effect::Redraw(self.bounds));
                }
                if self.reset_all.event(event, &mut out) {
                    out.push(Effect::Command(Command::ResetAll));
                }
                let mut listening = None;
                for shortcut in visible(&mut self.shortcuts, self.first_row) {
                    let action = shortcut.action;
                    if shortcut.chord.event(event, &mut out) {
                        listening = Some(action);
                        break;
                    }
                    if shortcut.reset.event(event, &mut out) {
                        out.push(Effect::Command(Command::Reset(action)));
                    }
                }
                if let Some(action) = listening {
                    self.listening = Some(action);
                    self.error.clear();
                    self.layout();
                    out.push(Effect::Command(Command::Listening(true)));
                    out.push(Effect::Redraw(self.bounds));
                }
            }
            Tab::Recording => {
                for row in &mut self.recording_rows {
                    if let Some(result) =
                        row.event(event, &self.theme, &mut self.recording, &mut out)
                    {
                        match result {
                            Ok(()) => {
                                out.push(Effect::Command(Command::Recording(
                                    self.recording.clone(),
                                )));
                            }
                            Err(error) => {
                                self.error = error;
                                out.push(Effect::Redraw(self.bounds));
                            }
                        }
                        break;
                    }
                }
            }
        }
        if editing != self.editing_number() {
            out.push(Effect::Redraw(self.bounds));
        }
        out
    }
}

fn visible(rows: &mut [Shortcut], first_row: usize) -> impl Iterator<Item = &mut Shortcut> {
    let shown = first_row..first_row + VISIBLE_HOTKEYS;
    rows.iter_mut().filter(move |row| shown.contains(&row.row))
}

/// Measured with made-up screens of 1920 × 1080 pixels at 30 pictures a second.
fn size_hint(quality: Quality) -> &'static str {
    match quality {
        Quality::Low => "1080p recording: ~4 MB/min for a screen, ~10 MB/min for video.",
        Quality::Medium => "1080p recording: ~6 MB/min for a screen, ~20 MB/min for video.",
        Quality::High => "1080p recording: ~8 MB/min for a screen, ~45 MB/min for video.",
    }
}

fn recording_row_y(index: usize, gif: bool) -> f64 {
    69.0 + index as f64 * 34.0 + if gif { 14.0 } else { 0.0 }
}

fn index<T: PartialEq>(choices: &[T], choice: &T) -> usize {
    choices
        .iter()
        .position(|item| item == choice)
        .unwrap_or_default()
}

/// `2 GB`, rounded down: a limit.
fn bytes(count: u64) -> String {
    const MB: u64 = 1024 * 1024;
    match count {
        0..MB => format!("{} KB", count / 1024),
        MB..0x4000_0000 => format!("{} MB", count / MB),
        _ => format!("{} GB", count / (1024 * MB)),
    }
}

fn button(title: &str) -> Button {
    Button::new(Face::Plain(title.into()))
}

fn hosts(addresses: &[String]) -> String {
    let hosts: Vec<_> = addresses.iter().map(|at| server::host(at)).collect();
    hosts.join(", ")
}

fn panel(canvas: &mut dyn Canvas, theme: &Theme, x: f64, y: f64, w: f64, h: f64) {
    let px = |n| theme.px(n);
    canvas.fill(
        &Path::rounded_rect(Rect::new(px(x), px(y), px(w), px(h)), px(9.0)),
        theme.panel,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::recording::RecordingCanvas;

    #[test]
    fn a_failed_check_opens_the_address_only_on_its_tab() {
        let settings = Settings::defaults(Platform::Mac);
        for (tab, opens) in [(Tab::Advanced, true), (Tab::General, false)] {
            let mut window = Window::new(&settings, Vec::new());
            window.open_server();
            let enter = Event::KeyDown {
                key: Key::Enter,
                repeat: false,
                modifiers: Default::default(),
                sign: None,
            };
            window.event(&enter, &RecordingCanvas::default());
            window.set_checked(None);
            window.tab = tab;
            let effects = window.set_checked(Some(Err("no".into())));
            let opened = |effect: &Effect<Command>| matches!(effect, Effect::EditText(Some(_)));
            assert_eq!(effects.iter().any(opened), opens);
        }
    }

    #[test]
    fn an_address_typed_and_not_checked_holds_back_a_restart() {
        let mut window = Window::new(&Settings::defaults(Platform::Mac), Vec::new());
        assert!(!window.unconfirmed());
        window.open_server();
        let text = &RecordingCanvas::default();
        window.event(&Event::Text("shots.example.com".into()), text);
        // Out of the field, the text stays shown.
        window.event(&Event::Focus(false), text);
        assert!(window.unconfirmed());
    }
}
