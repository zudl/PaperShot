use serde_json::json;

use super::*;

fn action(id: &str) -> &'static Action {
    ACTIONS.iter().find(|action| action.id == id).unwrap()
}

#[test]
fn settings_round_trip_and_resets() {
    let settings = json!({
        "capture.area.copy": ["Meta+Alt+Digit5", "Bogus", "Alt+F11"],
        "library.open": [],
        "edit.pen": ["KeyMissing"],
        "capture.previous.copy": ["Meta+KeyC"],
        "removed.id": ["F24"],
    });
    let mut map = Keymap::from_settings(Platform::Mac, Some(&settings));
    let pen = action("edit.pen");
    let previous = action("capture.previous.copy");
    let library = action("library.open");
    assert_eq!(map.bindings(pen), pen.defaults(Platform::Mac));
    assert!(map.bindings(previous).is_empty());
    assert!(map.bindings(library).is_empty());
    assert_eq!(
        map.to_settings(),
        Some(json!({
            "capture.area.copy": ["Alt+Meta+Digit5", "Alt+F11"],
            "library.open": []
        }))
    );

    let capture = action("capture.area.copy");
    map.rebind(capture, None).unwrap();
    let freed = capture.defaults(Platform::Mac)[0];
    map.rebind(previous, Some(freed)).unwrap();
    let settings = map.to_settings().unwrap();
    let mut reloaded = Keymap::from_settings(Platform::Mac, Some(&settings));
    assert_eq!(reloaded.overrides, map.overrides);
    assert_eq!(
        reloaded.reset(capture),
        Err(BindError::Conflict {
            action: previous.id,
            binding: freed
        })
    );

    reloaded.reset_all();
    assert_eq!(reloaded.to_settings(), None);
}

#[test]
fn a_default_that_came_later_gives_way_to_the_binding_of_the_user() {
    let settings = json!({ "edit.pen": ["Meta+Digit0"], "library.open": ["Meta+Minus"] });
    let mut map = Keymap::from_settings(Platform::Mac, Some(&settings));
    assert_eq!(map.to_settings(), Some(settings), "nothing else is saved");
    let labels = |map: &Keymap, id: &str| {
        let bindings = map.bindings(action(id)).iter();
        bindings.map(|b| b.label(Platform::Mac)).collect::<Vec<_>>()
    };
    assert_eq!(labels(&map, "edit.pen"), ["⌘0"]);
    assert_eq!(labels(&map, "library.open"), ["⌘-"]);
    assert_eq!(labels(&map, "edit.zoomFit"), ["⌘Num 0"]);
    assert_eq!(labels(&map, "edit.zoomOut"), ["⌘Num −"]);
    map.reset(action("edit.pen")).unwrap();
    assert_eq!(labels(&map, "edit.zoomFit"), ["⌘0", "⌘Num 0"], "given back");
}

#[test]
fn a_sign_of_another_layout_zooms_unless_the_user_took_its_key() {
    let event = Event::KeyDown {
        key: Key::BracketRight,
        repeat: false,
        modifiers: Modifiers {
            meta: true,
            ..Modifiers::default()
        },
        sign: Some(Key::Equal),
    };
    let does = |settings| {
        let map = Keymap::from_settings(Platform::Mac, Some(&settings));
        map.lookup(&event, Some(Scope::Edit)).unwrap().id
    };
    assert_eq!(does(json!({})), "edit.zoomIn");
    let own = json!({ "edit.widthUp": [], "edit.pen": ["Meta+BracketRight"] });
    assert_eq!(does(own), "edit.pen");
}
