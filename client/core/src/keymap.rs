mod defaults;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde_json::Value;

use crate::event::{Event, Key, Modifiers};

pub use defaults::{ACTIONS, DISCARD, MENU};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Windows,
    Linux,
}

impl Platform {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mac => "macOS",
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }

    pub fn bin(self) -> &'static str {
        match self {
            Self::Mac | Self::Linux => "Trash",
            Self::Windows => "Recycle Bin",
        }
    }

    /// Whether `⌘`, on Windows `Ctrl`, is held.
    pub fn command(self, modifiers: Modifiers) -> bool {
        match self {
            Self::Mac => modifiers.meta,
            Self::Windows | Self::Linux => modifiers.control,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Global,
    Select,
    Edit,
    Library,
}

impl Scope {
    fn conflicts_with(self, other: Self) -> bool {
        self == other || self == Self::Global || other == Self::Global
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modifier {
    Control,
    Alt,
    Shift,
    Meta,
}

impl Modifier {
    fn flag(self, modifiers: &mut Modifiers) -> &mut bool {
        match self {
            Self::Control => &mut modifiers.control,
            Self::Alt => &mut modifiers.alt,
            Self::Shift => &mut modifiers.shift,
            Self::Meta => &mut modifiers.meta,
        }
    }

    fn is_set(self, mut modifiers: Modifiers) -> bool {
        *self.flag(&mut modifiers)
    }

    fn settings_name(self) -> &'static str {
        match self {
            Self::Control => "Control",
            Self::Alt => "Alt",
            Self::Shift => "Shift",
            Self::Meta => "Meta",
        }
    }
}

const SETTINGS_ORDER: [Modifier; 4] = [
    Modifier::Control,
    Modifier::Alt,
    Modifier::Shift,
    Modifier::Meta,
];
const MAC_LABEL_ORDER: [Modifier; 4] = [
    Modifier::Control,
    Modifier::Shift,
    Modifier::Alt,
    Modifier::Meta,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl Binding {
    pub fn label(self, platform: Platform) -> String {
        let (order, separator) = match platform {
            Platform::Mac => (&MAC_LABEL_ORDER, ""),
            Platform::Windows | Platform::Linux => (&SETTINGS_ORDER, "+"),
        };
        let modifier_label = |modifier| match (platform, modifier) {
            (Platform::Mac, Modifier::Control) => "⌃",
            (Platform::Mac, Modifier::Alt) => "⌥",
            (Platform::Mac, Modifier::Shift) => "⇧",
            (Platform::Mac, Modifier::Meta) => "⌘",
            (Platform::Windows | Platform::Linux, Modifier::Control) => "Ctrl",
            (Platform::Windows | Platform::Linux, Modifier::Alt) => "Alt",
            (Platform::Windows | Platform::Linux, Modifier::Shift) => "Shift",
            (Platform::Windows, Modifier::Meta) => "Win",
            (Platform::Linux, Modifier::Meta) => "Super",
        };
        order
            .iter()
            .filter(|modifier| modifier.is_set(self.modifiers))
            .map(|&modifier| modifier_label(modifier))
            .chain(std::iter::once(key_label(self.key)))
            .collect::<Vec<_>>()
            .join(separator)
    }

    fn parse(value: &Value) -> Option<Self> {
        let mut parts = value.as_str()?.split('+');
        let last = parts.next_back()?;
        let named_modifier = |name| {
            SETTINGS_ORDER
                .into_iter()
                .find(|modifier| modifier.settings_name() == name)
        };
        let mut modifiers = Modifiers::default();
        for part in parts {
            let modifier = named_modifier(part)?;
            if std::mem::replace(modifier.flag(&mut modifiers), true) {
                return None;
            }
        }
        let key = serde_json::from_value(Value::String(last.to_owned())).ok()?;
        Some(Self { key, modifiers })
    }

    fn settings_value(self) -> Value {
        let Value::String(key) = serde_json::to_value(self.key).expect("serializable key") else {
            unreachable!("Key is a unit variant");
        };
        Value::String(
            SETTINGS_ORDER
                .iter()
                .filter(|modifier| modifier.is_set(self.modifiers))
                .map(|modifier| modifier.settings_name())
                .chain(std::iter::once(key.as_str()))
                .collect::<Vec<_>>()
                .join("+"),
        )
    }
}

pub fn key_label(key: Key) -> &'static str {
    match key {
        Key::KeyA => "A",
        Key::KeyB => "B",
        Key::KeyC => "C",
        Key::KeyD => "D",
        Key::KeyE => "E",
        Key::KeyF => "F",
        Key::KeyG => "G",
        Key::KeyH => "H",
        Key::KeyI => "I",
        Key::KeyJ => "J",
        Key::KeyK => "K",
        Key::KeyL => "L",
        Key::KeyM => "M",
        Key::KeyN => "N",
        Key::KeyO => "O",
        Key::KeyP => "P",
        Key::KeyQ => "Q",
        Key::KeyR => "R",
        Key::KeyS => "S",
        Key::KeyT => "T",
        Key::KeyU => "U",
        Key::KeyV => "V",
        Key::KeyW => "W",
        Key::KeyX => "X",
        Key::KeyY => "Y",
        Key::KeyZ => "Z",
        Key::Digit0 => "0",
        Key::Digit1 => "1",
        Key::Digit2 => "2",
        Key::Digit3 => "3",
        Key::Digit4 => "4",
        Key::Digit5 => "5",
        Key::Digit6 => "6",
        Key::Digit7 => "7",
        Key::Digit8 => "8",
        Key::Digit9 => "9",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::F13 => "F13",
        Key::F14 => "F14",
        Key::F15 => "F15",
        Key::F16 => "F16",
        Key::F17 => "F17",
        Key::F18 => "F18",
        Key::F19 => "F19",
        Key::F20 => "F20",
        Key::F21 => "F21",
        Key::F22 => "F22",
        Key::F23 => "F23",
        Key::F24 => "F24",
        Key::Numpad0 => "Num 0",
        Key::Numpad1 => "Num 1",
        Key::Numpad2 => "Num 2",
        Key::Numpad3 => "Num 3",
        Key::Numpad4 => "Num 4",
        Key::Numpad5 => "Num 5",
        Key::Numpad6 => "Num 6",
        Key::Numpad7 => "Num 7",
        Key::Numpad8 => "Num 8",
        Key::Numpad9 => "Num 9",
        Key::NumpadAdd => "Num +",
        Key::NumpadSubtract => "Num −",
        Key::NumpadMultiply => "Num ×",
        Key::NumpadDivide => "Num /",
        Key::NumpadDecimal => "Num .",
        Key::NumpadEnter => "Num ↩",
        Key::NumpadEqual => "Num =",
        Key::ArrowUp => "↑",
        Key::ArrowDown => "↓",
        Key::ArrowLeft => "←",
        Key::ArrowRight => "→",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "Page Up",
        Key::PageDown => "Page Down",
        Key::Insert => "Insert",
        Key::Delete => "⌦",
        Key::Backspace => "⌫",
        Key::Enter => "↩",
        Key::Escape => "Esc",
        Key::Space => "Space",
        Key::Tab => "Tab",
        Key::PrintScreen => "Print Screen",
        Key::Backquote => "`",
        Key::Minus => "-",
        Key::Equal => "=",
        Key::BracketLeft => "[",
        Key::BracketRight => "]",
        Key::Backslash => "\\",
        Key::IntlBackslash => "§",
        Key::Semicolon => ";",
        Key::Quote => "'",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Slash => "/",
    }
}

#[derive(Debug)]
pub struct Action {
    pub id: &'static str,
    pub scope: Scope,
    pub title: &'static str,
    pub group: &'static str,
    mac: &'static [Binding],
    windows: &'static [Binding],
    linux: &'static [Binding],
}

impl Action {
    pub fn find(id: &str) -> &'static Self {
        let action = ACTIONS.iter().find(|action| action.id == id);
        action.expect("an action")
    }

    /// In the menu; `area`: there is a last one.
    pub fn is_enabled(&self, area: bool, captured: impl FnOnce() -> bool) -> bool {
        match self.id {
            "capture.previous.copy" => area,
            "editor.openLatest" => captured(),
            _ => true,
        }
    }

    pub fn menu_title(&self, recording: bool, taken: bool) -> String {
        let title = match self.id {
            "record.toggle" if recording => "Stop Recording",
            _ => self.title,
        };
        let note = if taken { " (shortcut taken)" } else { "" };
        format!("{title}{note}")
    }

    pub fn defaults(&self, platform: Platform) -> &'static [Binding] {
        match platform {
            Platform::Mac => self.mac,
            Platform::Windows => self.windows,
            Platform::Linux => self.linux,
        }
    }

    /// For bindings the user chooses: defaults can hold a key reserved by the hotkey field.
    fn permits(&self, binding: Binding) -> bool {
        let Binding { key, modifiers } = binding;
        let modified = modifiers.control || modifiers.alt || modifiers.meta;
        if matches!(key, Key::Escape | Key::Backspace) {
            return false;
        }
        if matches!(
            key,
            Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight
        ) && !modified
            && matches!(self.scope, Scope::Select | Scope::Library)
        {
            return false;
        }
        if self.scope == Scope::Select && key == Key::Space {
            return false;
        }
        if self.scope == Scope::Library
            && modifiers == Modifiers::default()
            && matches!(key, Key::Enter | Key::NumpadEnter | Key::Space)
        {
            return false;
        }
        self.scope != Scope::Global
            || modified
            || matches!(
                key,
                Key::PrintScreen
                    | Key::F1
                    | Key::F2
                    | Key::F3
                    | Key::F4
                    | Key::F5
                    | Key::F6
                    | Key::F7
                    | Key::F8
                    | Key::F9
                    | Key::F10
                    | Key::F11
                    | Key::F12
                    | Key::F13
                    | Key::F14
                    | Key::F15
                    | Key::F16
                    | Key::F17
                    | Key::F18
                    | Key::F19
                    | Key::F20
                    | Key::F21
                    | Key::F22
                    | Key::F23
                    | Key::F24
            )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum BindError {
    InvalidBinding(Binding),
    Conflict {
        action: &'static str,
        binding: Binding,
    },
}

#[derive(Clone)]
pub struct Keymap {
    pub(crate) platform: Platform,
    overrides: BTreeMap<&'static str, Vec<Binding>>,
    /// What the overrides leave of defaults; never saved.
    yielded: BTreeMap<&'static str, Vec<Binding>>,
}

impl Keymap {
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            overrides: BTreeMap::new(),
            yielded: BTreeMap::new(),
        }
    }

    pub fn from_settings(platform: Platform, keys: Option<&Value>) -> Self {
        let mut map = Self::new(platform);
        if let Some(keys) = keys.and_then(Value::as_object) {
            for action in ACTIONS {
                let Some(values) = keys.get(action.id).and_then(Value::as_array) else {
                    continue;
                };
                let mut bindings = Vec::new();
                for binding in values
                    .iter()
                    .filter_map(Binding::parse)
                    .filter(|&binding| action.permits(binding))
                {
                    if !bindings.contains(&binding) {
                        bindings.push(binding);
                    }
                }
                if values.is_empty() || !bindings.is_empty() {
                    map.store(action, bindings);
                }
            }
        }
        // A chord freed by another override may still appear on its default action during load.
        loop {
            let conflicts: Vec<_> = map
                .rows()
                .filter(|(action, bindings)| {
                    map.overrides.contains_key(action.id)
                        && map.conflict(action, bindings).is_some()
                })
                .map(|(action, _)| action.id)
                .collect();
            if conflicts.is_empty() {
                break;
            }
            for id in conflicts {
                map.overrides.remove(id);
            }
            map.yield_zoom();
        }
        map
    }

    /// These defaults came later than the bindings of users, who keep theirs.
    fn yield_zoom(&mut self) {
        self.yielded.clear();
        for id in ["edit.zoomIn", "edit.zoomOut", "edit.zoomFit"] {
            let action = Action::find(id);
            let taken = |binding: &Binding| {
                self.overrides.iter().any(|(other, bindings)| {
                    *other != id
                        && Action::find(other).scope.conflicts_with(action.scope)
                        && bindings.contains(binding)
                })
            };
            let defaults = action.defaults(self.platform).iter().copied();
            let left = defaults.filter(|binding| !taken(binding)).collect();
            self.yielded.insert(id, left);
        }
    }

    /// The value of `keys` in `settings.json`; `None`: all defaults, leave the field out.
    pub fn to_settings(&self) -> Option<Value> {
        if self.overrides.is_empty() {
            return None;
        }
        let keys = self
            .overrides
            .iter()
            .map(|(&id, bindings)| {
                let values = bindings
                    .iter()
                    .map(|binding| binding.settings_value())
                    .collect();
                (id.to_owned(), Value::Array(values))
            })
            .collect();
        Some(Value::Object(keys))
    }

    pub fn rows(&self) -> impl Iterator<Item = (&'static Action, &[Binding])> {
        ACTIONS.iter().map(|action| (action, self.bindings(action)))
    }

    pub fn bindings(&self, action: &Action) -> &[Binding] {
        self.overrides
            .get(action.id)
            .or_else(|| self.yielded.get(action.id))
            .map_or_else(|| action.defaults(self.platform), Vec::as_slice)
    }

    pub fn hint(&self, id: &str, platform: Platform) -> String {
        let Some(action) = ACTIONS.iter().find(|action| action.id == id) else {
            return String::new();
        };
        match self.bindings(action).first() {
            Some(binding) => format!("{}  {}", action.title, binding.label(platform)),
            None => action.title.to_owned(),
        }
    }

    pub fn rebind(&mut self, action: &Action, binding: Option<Binding>) -> Result<(), BindError> {
        if let Some(binding) = binding.filter(|&binding| !action.permits(binding)) {
            return Err(BindError::InvalidBinding(binding));
        }
        self.replace(action, binding.as_slice())
    }

    pub fn reset(&mut self, action: &Action) -> Result<(), BindError> {
        self.replace(action, action.defaults(self.platform))
    }

    pub fn reset_all(&mut self) {
        self.overrides.clear();
        self.yielded.clear();
    }

    pub fn lookup(&self, event: &Event, foreground: Option<Scope>) -> Option<&'static Action> {
        let Event::KeyDown {
            key,
            repeat: false,
            modifiers,
            sign,
        } = *event
        else {
            return None;
        };
        let find = |key, own| {
            let binding = Binding { key, modifiers };
            self.rows()
                .find(|(action, bindings)| {
                    (action.scope == Scope::Global || foreground == Some(action.scope))
                        && self.overrides.contains_key(action.id) == own
                        && bindings.contains(&binding)
                })
                .map(|(action, _)| action)
        };
        find(key, true)
            .or_else(|| find(sign?, false))
            .or_else(|| find(key, false))
    }

    fn store(&mut self, action: &Action, bindings: Vec<Binding>) {
        if bindings == action.defaults(self.platform) {
            self.overrides.remove(action.id);
        } else {
            self.overrides.insert(action.id, bindings);
        }
        self.yield_zoom();
    }

    fn replace(&mut self, action: &Action, bindings: &[Binding]) -> Result<(), BindError> {
        if let Some((other, binding)) = self.conflict(action, bindings) {
            return Err(BindError::Conflict {
                action: other.id,
                binding,
            });
        }
        self.store(action, bindings.to_vec());
        Ok(())
    }

    fn conflict(
        &self,
        action: &Action,
        bindings: &[Binding],
    ) -> Option<(&'static Action, Binding)> {
        self.rows()
            .filter(|(other, _)| action.id != other.id && action.scope.conflicts_with(other.scope))
            .find_map(|(other, effective)| {
                let binding = bindings
                    .iter()
                    .copied()
                    .find(|binding| effective.contains(binding))?;
                Some((other, binding))
            })
    }
}
