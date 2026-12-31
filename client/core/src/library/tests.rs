use std::collections::HashMap;
use std::rc::Rc;

use super::*;
use crate::canvas::recording::{Op, RecordingCanvas};
use crate::event::{Button, Event, Key as Pressed, Modifiers, View};
use crate::geometry::{Point, Size};
use crate::keymap::Keymap;
use crate::surface::{Effect, Surface as _};
use crate::upload::Track;

const PLAIN: Modifiers = Modifiers {
    shift: false,
    control: false,
    alt: false,
    meta: false,
};
const COMMAND: Modifiers = Modifiers {
    meta: true,
    ..PLAIN
};
const SHIFT: Modifiers = Modifiers {
    shift: true,
    ..PLAIN
};

fn link(id: &str) -> Upload {
    Upload {
        account: "a".into(),
        server: "s".into(),
        public_id: id.into(),
        url: format!("https://example.test/m/{id}"),
        output_rev: 2,
        expires_at: u64::MAX,
    }
}

fn entry(key: Key, linked: bool) -> Entry {
    let is_here = matches!(key, Key::Local(_));
    Entry {
        output: 2,
        at: 1,
        day: "Today".into(),
        time: "14:05".into(),
        kind: Kind::Screenshot,
        bytes: 1,
        undo: 0,
        file: is_here.then(|| "one.png".into()),
        link: linked.then(|| (link("current1"), String::new())),
        older: Vec::new(),
        ended: false,
        kept: false,
        safe: false,
        same: false,
        ends: None,
        due: None,
        key,
    }
}

fn local(id: u64) -> Entry {
    entry(Key::Local(id), false)
}

fn cloud(id: &str) -> Entry {
    entry(Key::Cloud(id.into()), true)
}

fn window(entries: Vec<Entry>) -> Library {
    let mut library = Library::new(Platform::Mac, Rc::new(Keymap::new(Platform::Mac)));
    let view = View {
        size: Size {
            width: 768.0,
            height: 620.0,
        },
        scale: 1.0,
        dark: false,
    };
    send(&mut library, Event::View(view));
    library.tell(Cloud::Ready, Space::default(), HashMap::new());
    library.replace(entries);
    library
}

fn send(library: &mut Library, event: Event) -> Vec<Command> {
    let effects = library.event(&event, &RecordingCanvas::default());
    let commands = effects.into_iter().filter_map(|effect| match effect {
        Effect::Command(Command::Thumbnails(..)) => None,
        Effect::Command(command) => Some(command),
        _ => None,
    });
    commands.collect()
}

/// In the first row.
fn at(index: usize) -> Point {
    Point::new(120.0 + 176.0 * index as f64, 180.0)
}

fn down(library: &mut Library, at: Point, modifiers: Modifiers) {
    let (button, clicks) = (Button::Primary, 1);
    let event = Event::PointerDown {
        at,
        button,
        clicks,
        modifiers,
    };
    send(library, event);
}

fn click(library: &mut Library, index: usize, modifiers: Modifiers) {
    let (at, button) = (at(index), Button::Primary);
    down(library, at, modifiers);
    let event = Event::PointerUp {
        at,
        button,
        modifiers,
    };
    send(library, event);
}

fn key(library: &mut Library, key: Pressed, modifiers: Modifiers) -> Vec<Command> {
    let event = Event::KeyDown {
        key,
        modifiers,
        repeat: false,
        sign: None,
    };
    send(library, event)
}

fn revision(item: u64) -> Revision {
    Revision { item, output: 2 }
}

#[test]
fn copy_link_and_delete_use_the_selected_revisions() {
    let entries = vec![local(5), local(4), local(3), cloud("cloud123")];
    let mut grid = window(entries);
    click(&mut grid, 0, PLAIN);
    click(&mut grid, 2, SHIFT);
    click(&mut grid, 1, PLAIN);
    assert_eq!(
        key(&mut grid, Pressed::KeyC, COMMAND),
        [Command::Copy(vec![revision(5), revision(3)])]
    );
    assert_eq!(
        key(&mut grid, Pressed::Backspace, PLAIN),
        [Command::Delete(vec![5, 3], vec![])]
    );
    // With one that is not here there are no files of all of them.
    click(&mut grid, 3, PLAIN);
    assert!(key(&mut grid, Pressed::KeyC, COMMAND).is_empty());
    assert_eq!(
        key(&mut grid, Pressed::Backspace, PLAIN),
        [Command::Delete(vec![5, 3], vec![link("current1")])]
    );
    assert_eq!(
        key(&mut grid, Pressed::Enter, COMMAND),
        [Command::CopyLinks(vec![(None, link("current1"))])]
    );
    // Without an answer of the server nothing is deleted there.
    grid.tell(Cloud::Away(None), Space::default(), HashMap::new());
    assert_eq!(
        key(&mut grid, Pressed::Backspace, PLAIN),
        [Command::Delete(vec![5, 3], vec![])]
    );
}

#[test]
fn arrows_pressed_while_loading_select_what_they_would_later() {
    let keys = Rc::new(Keymap::new(Platform::Windows));
    let mut library = Library::new(Platform::Windows, keys);
    key(&mut library, Pressed::ArrowRight, PLAIN);
    key(&mut library, Pressed::ArrowRight, SHIFT);
    library.replace((1..=3).rev().map(local).collect());
    assert_eq!(
        key(&mut library, Pressed::Delete, PLAIN),
        [Command::Delete(vec![3, 2], vec![])]
    );
}

#[test]
fn a_drag_takes_files_out_or_once_one_is_ticked_selects_from_here_to_there() {
    let mut grid = window((1..=4).rev().map(local).collect());
    let pull = |grid: &mut Library, from, to| {
        down(grid, at(from), PLAIN);
        let (at, modifiers) = (at(to), PLAIN);
        send(grid, Event::PointerMove { at, modifiers })
    };
    let dragged = pull(&mut grid, 1, 2);
    assert!(matches!(&dragged[..], [Command::Drag(_, all)] if *all == [revision(3)]));

    click(&mut grid, 0, COMMAND);
    click(&mut grid, 1, COMMAND);
    assert!(pull(&mut grid, 1, 3).is_empty());
    assert_eq!(
        key(&mut grid, Pressed::KeyC, COMMAND),
        [Command::Copy((1..=4).rev().map(revision).collect())]
    );
}

#[test]
fn nothing_out_of_sight_stays_selected() {
    let mut failed = window(vec![local(2), local(1)]);
    let tracks = HashMap::from([(Key::Local(1), Track::Failed("Upload failed"))]);
    failed.tell(Cloud::Ready, Space::default(), tracks);
    click(&mut failed, 0, PLAIN);
    failed.show_only(3);
    assert!(key(&mut failed, Pressed::Backspace, PLAIN).is_empty());
    click(&mut failed, 0, PLAIN);
    assert_eq!(
        key(&mut failed, Pressed::Backspace, PLAIN),
        [Command::Delete(vec![1], vec![])]
    );
}

#[test]
fn a_clean_up_chooses_by_itself_only_what_the_cloud_has() {
    let safe = Entry {
        safe: true,
        kind: Kind::Video,
        bytes: 7,
        ..entry(Key::Local(3), true)
    };
    let kept = Entry {
        kept: true,
        ..safe.clone()
    };
    let shared = Entry {
        older: vec![link("older123")],
        key: Key::Local(4),
        ..safe.clone()
    };
    let only = Entry {
        kind: Kind::Video,
        ..local(2)
    };
    let mut grid = window(vec![shared, safe, only.clone(), cloud("cloud123")]);
    let click_at = |grid: &mut Library, at| {
        down(grid, at, PLAIN);
        let (button, modifiers) = (Button::Primary, PLAIN);
        let event = Event::PointerUp {
            at,
            button,
            modifiers,
        };
        send(grid, event)
    };
    let review = |grid: &mut Library, offer| {
        grid.open_storage();
        let at = grid.offer_at(offer);
        click_at(grid, at);
        let at = grid.remove_at();
        click_at(grid, at)
    };
    let expected = CleanUp {
        safe: vec![revision(3)],
        only: vec![],
        ending: 0,
        frees: [7, 0],
    };
    assert_eq!(review(&mut grid, 0), [Command::CleanUp(expected)]);
    assert!(
        review(&mut grid, 1).is_empty(),
        "recordings: none is chosen"
    );

    let mut grid = window(vec![kept, only]);
    assert!(review(&mut grid, 0).is_empty());
}

#[test]
fn escape_lets_go_and_never_closes_the_library() {
    let mut grid = window(vec![local(5), local(4)]);
    let escape = |grid: &mut Library| {
        let key = Event::KeyDown {
            key: Pressed::Escape,
            repeat: false,
            modifiers: PLAIN,
            sign: None,
        };
        let effects = grid.event(&key, &RecordingCanvas::default());
        assert!(!effects.contains(&Effect::Close));
    };
    click(&mut grid, 0, COMMAND);
    escape(&mut grid);
    assert!(key(&mut grid, Pressed::KeyC, COMMAND).is_empty());
    grid.done(window::Done::Downloaded);
    escape(&mut grid);
}

#[test]
fn a_look_says_what_it_could_not_load_and_offers_only_what_can_be_done() {
    let mut grid = window(vec![entry(Key::Cloud("current1".into()), true)]);
    let texts = |grid: &mut Library| {
        let mut canvas = RecordingCanvas::default();
        grid.paint(&mut canvas);
        let texts = canvas.0.iter().filter_map(|op| match op {
            Op::Text(..) => Some(format!("{op:?}")),
            _ => None,
        });
        texts.collect::<Vec<_>>()
    };
    let has = |texts: &[String], what: &str| texts.iter().any(|text| text.contains(what));
    // The lowest one: the bar above has its own.
    let button = |grid: &mut Library| {
        let mut canvas = RecordingCanvas::default();
        grid.paint(&mut canvas);
        let buttons = canvas.0.into_iter().filter_map(|op| match op {
            Op::Text(text, _, at, color, _) if text == "Download" => Some((at.y, color)),
            _ => None,
        });
        buttons.max_by(|a, b| a.0.total_cmp(&b.0)).unwrap()
    };
    grid.tell(Cloud::Ready, Space::default(), HashMap::new());
    key(&mut grid, Pressed::ArrowRight, PLAIN);
    key(&mut grid, Pressed::Enter, PLAIN);
    let online = button(&mut grid);
    assert!(has(&texts(&mut grid), "Loading…"));
    grid.looked("current1", None, Seen::Failed);
    assert!(has(&texts(&mut grid), "Could not load"));

    grid.tell(Cloud::Away(None), Space::default(), HashMap::new());
    assert!(has(&texts(&mut grid), "Offline"));
    let offline = button(&mut grid);
    assert_eq!(offline.0, online.0);
    assert_ne!(offline.1, online.1, "grey");
}
