use super::{Action, Binding, Scope};
use crate::event::{Key::*, Modifiers};

const NONE: Modifiers = Modifiers {
    shift: false,
    control: false,
    alt: false,
    meta: false,
};
const CMD: Modifiers = Modifiers { meta: true, ..NONE };
const CTRL: Modifiers = Modifiers {
    control: true,
    ..NONE
};
const OPT_CMD: Modifiers = Modifiers { alt: true, ..CMD };
const CTRL_ALT: Modifiers = Modifiers { alt: true, ..CTRL };
const SHIFT_CMD: Modifiers = Modifiers { shift: true, ..CMD };
const CTRL_SHIFT: Modifiers = Modifiers {
    shift: true,
    ..CTRL
};
const SHIFT_OPT_CMD: Modifiers = Modifiers {
    shift: true,
    ..OPT_CMD
};
const CTRL_ALT_SHIFT: Modifiers = Modifiers {
    shift: true,
    ..CTRL_ALT
};

macro_rules! actions {
    ($( $scope:ident $group:literal { $( $id:literal, $title:literal => $mac:expr $(; $windows:expr $(; $linux:expr)?)? ),* $(,)? } )*) => {
        &[$(
            $(Action {
                id: $id,
                title: $title,
                scope: Scope::$scope,
                group: $group,
                mac: $mac,
                windows: actions!(@other $mac $(, $windows)?),
                linux: actions!(@other $mac $(, $windows $(, $linux)?)?),
            },)*
        )*]
    };
    (@other $mac:expr, $windows:expr) => { $windows };
    (@other $mac:expr, $windows:expr, $linux:expr) => { $linux };
    (@other $mac:expr) => { $mac };
}

pub static ACTIONS: &[Action] = actions! {
    Global "Capture" {
        "capture.area.copy", "Capture Area" => &[chord(Digit5, OPT_CMD)]; &[chord(Digit5, CTRL_ALT)],
        "capture.screen.copy", "Capture Screen" => &[chord(Digit6, OPT_CMD)]; &[chord(Digit6, CTRL_ALT)],
        "capture.previous.copy", "Capture Last Area" => &[],
        "capture.area.annotate", "Annotate on Screen" => &[chord(Digit8, OPT_CMD)]; &[chord(Digit8, CTRL_ALT)],
        "capture.area.link", "Upload Area" => &[chord(Digit7, OPT_CMD)]; &[chord(Digit7, CTRL_ALT)],
    }
    Global "Recording" {
        "record.toggle", "Record Video" => &[chord(Digit9, OPT_CMD)]; &[chord(Digit9, CTRL_ALT)],
    }
    Global "Captures" {
        "editor.openLatest", "Open Last Capture" => &[chord(Digit0, OPT_CMD)]; &[chord(Digit0, CTRL_ALT)],
        // KDE never fires Shift with a digit.
        "library.open", "Library" => &[chord(Digit0, SHIFT_OPT_CMD)]; &[chord(Digit0, CTRL_ALT_SHIFT)]; &[chord(Digit4, CTRL_ALT)],
    }
    Select "Selection" {
        "select.previousArea", "Last Area" => &[key(KeyR)],
        "select.wholeMonitor", "Whole Screen" => &[key(KeyF)],
    }
    Edit "Editor" {
        "edit.arrow", "Arrow" => &[chord(Digit1, CMD), key(KeyA)]; &[chord(Digit1, CTRL), key(KeyA)],
        "edit.rectangle", "Rectangle" => &[chord(Digit2, CMD), key(KeyR)]; &[chord(Digit2, CTRL), key(KeyR)],
        "edit.line", "Line" => &[chord(Digit3, CMD), key(KeyL)]; &[chord(Digit3, CTRL), key(KeyL)],
        "edit.ellipse", "Ellipse" => &[chord(Digit4, CMD), key(KeyO)]; &[chord(Digit4, CTRL), key(KeyO)],
        "edit.pen", "Pen" => &[chord(Digit5, CMD), key(KeyP)]; &[chord(Digit5, CTRL), key(KeyP)],
        "edit.label", "Label" => &[chord(Digit6, CMD), key(KeyT)]; &[chord(Digit6, CTRL), key(KeyT)],
        "edit.labelWithArrow", "Label with Arrow" => &[chord(Digit7, CMD), key(KeyW)]; &[chord(Digit7, CTRL), key(KeyW)],
        "edit.redact", "Redact" => &[chord(Digit8, CMD), key(KeyB)]; &[chord(Digit8, CTRL), key(KeyB)],
        "edit.select", "Select" => &[key(KeyV)],
        "edit.highlighter", "Highlighter" => &[key(KeyH)],
        "edit.steps", "Steps" => &[key(KeyN)],
        "edit.crop", "Crop" => &[key(KeyC)],
        "edit.widthDown", "Decrease Stroke Width" => &[chord(BracketLeft, CMD)]; &[chord(BracketLeft, CTRL)],
        "edit.widthUp", "Increase Stroke Width" => &[chord(BracketRight, CMD)]; &[chord(BracketRight, CTRL)],
        "edit.zoomIn", "Zoom In" => &[chord(Equal, CMD), chord(Equal, SHIFT_CMD), chord(NumpadAdd, CMD)]; &[chord(Equal, CTRL), chord(Equal, CTRL_SHIFT), chord(NumpadAdd, CTRL)],
        "edit.zoomOut", "Zoom Out" => &[chord(Minus, CMD), chord(NumpadSubtract, CMD)]; &[chord(Minus, CTRL), chord(NumpadSubtract, CTRL)],
        "edit.zoomFit", "Fit to Window or 100%" => &[chord(Digit0, CMD), chord(Numpad0, CMD)]; &[chord(Digit0, CTRL), chord(Numpad0, CTRL)],
        "edit.undo", "Undo" => &[chord(KeyZ, CMD)]; &[chord(KeyZ, CTRL)],
        "edit.redo", "Redo" => &[chord(KeyZ, SHIFT_CMD)]; &[chord(KeyZ, CTRL_SHIFT)],
        "edit.duplicate", "Duplicate" => &[chord(KeyD, CMD)]; &[chord(KeyD, CTRL)],
        "edit.delete", "Delete" => &[key(Backspace), key(Delete)]; &[key(Delete)],
        "edit.copy", "Copy" => &[chord(KeyC, CMD)]; &[chord(KeyC, CTRL)],
        "edit.save", "Save As…" => &[chord(KeyS, CMD)]; &[chord(KeyS, CTRL)],
        "edit.upload", "Upload" => &[chord(KeyU, CMD)]; &[chord(KeyU, CTRL)],
        "edit.copyAndClose", "Copy and Close" => &[key(Enter), chord(KeyC, OPT_CMD)]; &[key(Enter), chord(KeyC, CTRL_SHIFT)],
    }
    Library "Library" {
        "library.copy", "Copy" => &[chord(KeyC, CMD)]; &[chord(KeyC, CTRL)],
        "library.link", "Copy Link" => &[chord(Enter, CMD)]; &[chord(Enter, CTRL)],
        "library.delete", "Delete" => &[key(Backspace), key(Delete)]; &[key(Delete)],
    }
};

const fn key(key: crate::event::Key) -> Binding {
    chord(key, NONE)
}

const fn chord(key: crate::event::Key, modifiers: Modifiers) -> Binding {
    Binding { key, modifiers }
}

/// The groups of actions in the menu of the icon. During a recording `DISCARD` ends the first.
pub const MENU: [&[&str]; 3] = [
    &["capture.area.copy", "capture.screen.copy", "record.toggle"],
    &[
        "capture.previous.copy",
        "capture.area.annotate",
        "capture.area.link",
    ],
    &["editor.openLatest", "library.open"],
];

pub const DISCARD: &str = "Discard Recording";
