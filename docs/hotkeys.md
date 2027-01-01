# Hotkeys

## System

- `client/core/src/keymap/defaults.rs`: Settings, menus, tooltips.
- Scopes: global, select (area selection), edit (overlay annotation + Editor), library. Global conflicts with all, others within themselves.
- Physical keys with US labels on both platforms. Initial key down with exact modifiers. Default Cmd/Ctrl with + and − follow the layout.
- `settings.json` stores overrides in `keys`, e.g. `{"keys":{"capture.area.copy":["Alt+Meta+Digit5"],"library.open":[]}}`. `[]` disables an action. Invalid entries are ignored; none valid, or a conflict: defaults. Resetting one action refuses conflicts.
- Global chords require a non-Shift modifier, F1–F24 or PrtScn. Rebinding reserves Esc and Backspace. OS refusal marks a loaded or reset-all chord Taken. Rebind and reset-one refuse a newly taken chord.
- Esc exits selection, closes Editor keeping edits and never stops recording.
- `⌘W`, `Ctrl+W` = close button of Editor, Trim, Library, Settings, before bindings.
- macOS uses exclusive `RegisterEventHotKey` through menu tracking. Windows uses `RegisterHotKey` (Ctrl+Alt can act as AltGr).
- Capture and record switch mode keeping the selection. Capture Screen is ignored while annotating.

## Select

Fixed holds: centre ⌥/Alt (the pressed point is the middle; live; at an edge both sides stop), square Shift, move Space; held-on-entry modifiers ignored until released, one snapshot for all monitors. Previous area and whole monitor commit at once (annotating, recording: select). Fixed: arrows 1 px, Shift+arrows 10 px, Esc/right click (macOS: also ⌃click) exits.

## Edit

Text focus keeps modified shortcuts. Esc ends editing, Enter commits, Shift+Enter adds a line. Crop applies on Enter or double-click. Shift constrains angles and proportions. ⌥/Alt centres shapes, crops and handles except text, pen and steps. Number, colour, name, address fields: Enter accepts, Esc cancels. Tab switches size fields. Editor: a mouse wheel, pinch or Cmd/Ctrl+scroll zooms; two fingers or Space+drag pan. Zoom defaults give way to a user's binding. While resizing, Shift inverts the lock.

## Record

Global `record.toggle` enters and leaves record mode, records the chosen area, stops. Focused area: Enter records, arrows, Esc. The bar never has the keyboard: Discard Recording has no chord: the menu shows it only during a recording.

Trim: Space plays, ←/→ step, Esc closes keeping the cut. Edit bindings include undo, redo, copy, copy and close, Save As…, upload.

## Library

Click selects one, Shift extends from the last clicked, Cmd/Ctrl or the circle toggles; the bookmark protects. A drag from a circle ticks a run, from a ticked one unticks; from a card takes its file out, or all selected. Cmd/Ctrl+A: all shown. Arrows navigate, Enter, double-click open. Esc: sheet, selection, order, never the window.
