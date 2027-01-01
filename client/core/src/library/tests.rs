use std::collections::HashMap;
use std::rc::Rc;

use super::*;
use crate::canvas::recording::{Op, RecordingCanvas};
use crate::event::{Button, Event, Key as Pressed, Modifiers, View};
use crate::geometry::{PixelSize, Point, Size};
use crate::history::{Item, Meta};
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
        date: String::new(),
        updated: 1,
        updated_date: String::new(),
        kind: Kind::Screenshot,
        bytes: 1,
        undo: 0,
        file: is_here.then(|| "one.png".into()),
        link: linked.then(|| (link("current1"), String::new())),
        older: Vec::new(),
        ended: false,
        linked,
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
    Point::new(120.0 + 176.0 * index as f64, 140.0)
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

fn up(library: &mut Library, at: Point, modifiers: Modifiers) {
    let button = Button::Primary;
    let event = Event::PointerUp {
        at,
        button,
        modifiers,
    };
    send(library, event);
}

fn go(library: &mut Library, at: Point) -> Vec<Command> {
    let modifiers = PLAIN;
    send(library, Event::PointerMove { at, modifiers })
}

fn click(library: &mut Library, index: usize, modifiers: Modifiers) {
    down(library, at(index), modifiers);
    up(library, at(index), modifiers);
}

fn click_at(library: &mut Library, at: Point) {
    down(library, at, PLAIN);
    up(library, at, PLAIN);
}

/// Of the circle, in the first row.
fn tick(index: usize) -> Point {
    Point::new(55.0 + 176.0 * index as f64, 99.0)
}

fn drag_ticks(library: &mut Library, from: usize, to: usize) {
    down(library, tick(from), PLAIN);
    go(library, at(to));
    up(library, at(to), PLAIN);
}

/// The captures here that are selected.
fn selected(library: &mut Library) -> Vec<u64> {
    match &key(library, Pressed::Backspace, PLAIN)[..] {
        [Command::Delete(ids, _)] => ids.clone(),
        _ => Vec::new(),
    }
}

fn is_said(library: &mut Library, what: &str) -> bool {
    let mut canvas = RecordingCanvas::default();
    library.paint(&mut canvas);
    let mut all = canvas.0.iter();
    all.any(|op| matches!(op, Op::Text(text, ..) if text == what))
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
    click(&mut grid, 1, COMMAND);
    assert_eq!(
        key(&mut grid, Pressed::KeyC, COMMAND),
        [Command::Copy(vec![revision(5), revision(3)])]
    );
    assert_eq!(
        key(&mut grid, Pressed::Backspace, PLAIN),
        [Command::Delete(vec![5, 3], vec![])]
    );
    // Of a mixed selection those that are here.
    click(&mut grid, 3, COMMAND);
    assert!(is_said(&mut grid, "Copy 2"));
    assert_eq!(
        key(&mut grid, Pressed::KeyC, COMMAND),
        [Command::Copy(vec![revision(5), revision(3)])]
    );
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
fn a_drag_from_a_circle_ticks_the_run_to_the_pointer_or_takes_it_away() {
    let mut grid = window((1..=8).rev().map(local).collect());
    click(&mut grid, 3, PLAIN);
    down(&mut grid, tick(0), PLAIN);
    go(&mut grid, at(2));
    go(&mut grid, at(1));
    assert_eq!(selected(&mut grid), [8, 7, 5], "back, and elsewhere stays");
    // Out of the window, below the last row.
    go(&mut grid, Point::new(at(1).x, 900.0));
    up(&mut grid, Point::new(at(1).x, 900.0), PLAIN);
    assert_eq!(selected(&mut grid), [8, 7, 6, 5, 4, 3]);

    drag_ticks(&mut grid, 2, 1);
    assert_eq!(selected(&mut grid), [8, 5, 4, 3]);
    drag_ticks(&mut grid, 2, 2);
    assert_eq!(selected(&mut grid), [8, 6, 5, 4, 3]);
}

#[test]
fn a_run_near_the_edge_scrolls_until_the_release() {
    let mut grid = window((1..=40).rev().map(local).collect());
    down(&mut grid, tick(0), PLAIN);
    go(&mut grid, Point::new(700.0, 610.0));
    let before = selected(&mut grid).len();
    for _ in 0..400 {
        send(&mut grid, Event::Wake);
    }
    assert!(before < 40);
    assert_eq!(selected(&mut grid).len(), 40);
    up(&mut grid, Point::new(700.0, 610.0), PLAIN);
    let text = RecordingCanvas::default();
    assert!(grid.event(&Event::Wake, &text).is_empty());
}

#[test]
fn a_drag_from_a_card_takes_out_its_file_or_all_selected() {
    let mut grid = window(vec![local(5), local(4), local(3), cloud("cloud123")]);
    let pull = |grid: &mut Library, from| {
        down(grid, at(from), PLAIN);
        let mut near = at(from);
        near.x += 2.0;
        assert!(go(grid, near).is_empty(), "still a click");
        near.x += 2.0;
        let dragged = go(grid, near);
        assert!(go(grid, at(2)).is_empty(), "asked once");
        up(grid, at(2), PLAIN);
        match &dragged[..] {
            [Command::Drag(_, all)] => all.iter().map(|one| one.item).collect(),
            _ => Vec::new(),
        }
    };
    assert_eq!(pull(&mut grid, 1), [4]);
    assert!(selected(&mut grid).is_empty());

    drag_ticks(&mut grid, 0, 1);
    assert_eq!(pull(&mut grid, 2), [3]);
    assert_eq!(pull(&mut grid, 1), [5, 4]);
    assert_eq!(selected(&mut grid), [5, 4]);

    assert!(pull(&mut grid, 3).is_empty());
    assert!(is_said(&mut grid, "Download from Cloud first"));
    click(&mut grid, 3, COMMAND);
    assert_eq!(pull(&mut grid, 0), [5, 4]);
    assert!(is_said(&mut grid, "2 of 3 · 1 Cloud only"));
}

#[test]
fn a_drag_starts_only_with_what_is_selected_and_seen_then() {
    let size = PixelSize {
        width: 1,
        height: 1,
    };
    let ready = |id: u64| {
        let mut meta = Meta::new(id, size);
        (meta.rev, meta.output_rev) = (2, 2);
        let output = PathBuf::from("one.png");
        UploadItem {
            snapshot: output.clone(),
            item: Item { output, meta },
            hold: Arc::default(),
        }
    };
    let older = |id: u64| Entry {
        older: vec![link("older123")],
        ..local(id)
    };
    let mut grid = window(vec![older(2), older(1)]);
    grid.show_only(7);
    let mut starts = |after: Vec<Entry>| {
        grid.replace(vec![older(2), older(1)]);
        drag_ticks(&mut grid, 0, 1);
        down(&mut grid, at(0), PLAIN);
        let asked = go(&mut grid, at(1));
        let [Command::Drag(gesture, all)] = &asked[..] else {
            panic!("{asked:?}");
        };
        assert_eq!(*all, [revision(2), revision(1)]);
        grid.replace(after);
        let effects = grid.drag_files(*gesture, vec![ready(2), ready(1)]);
        up(&mut grid, at(1), PLAIN);
        key(&mut grid, Pressed::Escape, PLAIN);
        !effects.is_empty()
    };
    assert!(starts(vec![older(3), older(2), older(1)]));
    // The last older link of the other one ended: it is out of sight.
    assert!(!starts(vec![older(2), local(1)]));
    let edited = Entry {
        output: 3,
        ..older(1)
    };
    assert!(!starts(vec![older(2), edited]));
}

#[test]
fn a_release_elsewhere_is_no_click_without_a_movement_before_it() {
    let mut grid = window(vec![local(5), local(4), local(3)]);
    click(&mut grid, 0, PLAIN);
    down(&mut grid, at(1), PLAIN);
    up(&mut grid, Point::new(-50.0, 180.0), PLAIN);
    assert_eq!(selected(&mut grid), [5]);
    down(&mut grid, tick(1), PLAIN);
    up(&mut grid, at(2), PLAIN);
    assert_eq!(selected(&mut grid), [5, 4, 3]);
}

#[test]
fn a_click_selects_one_and_a_double_click_opens_whatever_is_selected() {
    let mut grid = window(vec![local(5), local(4), local(3)]);
    drag_ticks(&mut grid, 0, 2);
    click(&mut grid, 1, PLAIN);
    assert_eq!(selected(&mut grid), [4]);
    drag_ticks(&mut grid, 0, 2);
    drag_ticks(&mut grid, 0, 0);
    click(&mut grid, 1, PLAIN);
    let (at, button) = (at(1), Button::Primary);
    let second = Event::PointerDown {
        at,
        button,
        clicks: 2,
        modifiers: PLAIN,
    };
    assert_eq!(send(&mut grid, second), [Command::Open(4)]);
}

#[test]
fn empty_circles_go_with_the_run() {
    let ends = [
        Event::Focus(false),
        Event::PointerUp {
            at: tick(0),
            button: Button::Primary,
            modifiers: PLAIN,
        },
    ];
    for end in ends {
        let mut grid = window(vec![local(5), local(4)]);
        click(&mut grid, 0, PLAIN);
        down(&mut grid, tick(0), PLAIN);
        let effects = grid.event(&end, &RecordingCanvas::default());
        let grid_seen = |effect: &Effect<Command>| match effect {
            Effect::Redraw(area) => area.contains(at(1)),
            _ => false,
        };
        assert!(effects.iter().any(grid_seen));
    }
}

#[test]
fn a_list_that_changes_under_a_press_changes_only_what_is_gone() {
    let list = |ids: &[u64]| ids.iter().copied().map(local).collect::<Vec<_>>();
    let mut grid = window(list(&[5, 4, 3, 2]));
    click(&mut grid, 3, COMMAND);
    down(&mut grid, tick(0), PLAIN);
    go(&mut grid, at(1));
    // A new one, and an earlier selected one deleted.
    grid.replace(list(&[6, 5, 4, 3]));
    assert_eq!(selected(&mut grid), [5, 4]);
    go(&mut grid, at(3));
    assert_eq!(selected(&mut grid), [5, 4, 3]);
    grid.replace(list(&[6, 4, 3]));
    go(&mut grid, at(0));
    assert_eq!(selected(&mut grid), [4, 3], "its first card is gone");
    up(&mut grid, at(0), PLAIN);

    key(&mut grid, Pressed::Escape, PLAIN);
    down(&mut grid, at(1), PLAIN);
    grid.replace(list(&[7, 6, 4, 3]));
    up(&mut grid, at(1), PLAIN);
    assert_eq!(
        selected(&mut grid),
        [4],
        "the pressed one, not the one there now"
    );

    // Not written yet: the drag waits for it.
    let unwritten = Entry {
        file: None,
        ..local(4)
    };
    grid.replace(vec![unwritten, local(3)]);
    down(&mut grid, at(0), PLAIN);
    assert!(go(&mut grid, at(1)).is_empty());
    grid.replace(list(&[4, 3]));
    assert!(matches!(&go(&mut grid, at(2))[..], [Command::Drag(_, all)] if *all == [revision(4)]));
}

#[test]
fn shift_selects_from_the_card_clicked_or_ticked_last() {
    let mut grid = window((1..=4).rev().map(local).collect());
    click(&mut grid, 1, PLAIN);
    click(&mut grid, 3, SHIFT);
    assert_eq!(selected(&mut grid), [3, 2, 1]);
    // On the circle too, from the same card.
    down(&mut grid, tick(0), SHIFT);
    up(&mut grid, tick(0), SHIFT);
    assert_eq!(selected(&mut grid), [4, 3]);
    key(&mut grid, Pressed::ArrowRight, SHIFT);
    key(&mut grid, Pressed::ArrowRight, SHIFT);
    key(&mut grid, Pressed::ArrowRight, SHIFT);
    assert_eq!(selected(&mut grid), [3, 2, 1]);

    click(&mut grid, 2, COMMAND);
    assert_eq!(selected(&mut grid), [3, 1]);
    click(&mut grid, 3, SHIFT);
    assert_eq!(selected(&mut grid), [2, 1], "from the one taken away");

    drag_ticks(&mut grid, 0, 1);
    click(&mut grid, 2, SHIFT);
    assert_eq!(selected(&mut grid), [4, 3, 2]);
    key(&mut grid, Pressed::Escape, PLAIN);
    click(&mut grid, 2, SHIFT);
    assert_eq!(selected(&mut grid), [2]);
}

#[test]
fn a_click_on_the_bookmark_keeps_and_neither_selects_nor_drags() {
    let kept = Entry {
        kept: true,
        ..local(4)
    };
    let mut grid = window(vec![local(5), kept, cloud("cloud123")]);
    let mark = |index: usize| Point::new(190.0 + 176.0 * index as f64, 95.0);
    let mut press = |index, to: Point| {
        down(&mut grid, mark(index), PLAIN);
        let mut all = go(&mut grid, to);
        let (at, button, modifiers) = (to, Button::Primary, PLAIN);
        let event = Event::PointerUp {
            at,
            button,
            modifiers,
        };
        all.extend(send(&mut grid, event));
        all
    };
    assert_eq!(press(0, mark(0)), [Command::Keep(vec![5], true)]);
    assert_eq!(press(1, mark(1)), [Command::Keep(vec![4], false)]);
    assert!(press(0, at(1)).is_empty());
    assert!(selected(&mut grid).is_empty());
    click_at(&mut grid, mark(2));
    assert_eq!(
        key(&mut grid, Pressed::Backspace, PLAIN),
        [Command::Delete(vec![], vec![link("current1")])],
        "no copy here: a card as everywhere"
    );

    // Of several the line of the menu has a tick once all are kept.
    click(&mut grid, 0, PLAIN);
    click(&mut grid, 1, COMMAND);
    let menu = Event::PointerDown {
        at: at(0),
        button: Button::Secondary,
        clicks: 1,
        modifiers: PLAIN,
    };
    let effects = grid.event(&menu, &RecordingCanvas::default());
    let asked = effects.iter().find_map(|effect| match effect {
        Effect::Menu(menu) => Some(menu),
        _ => None,
    });
    let asked = asked.unwrap();
    assert!(asked.checked.is_empty());
    let keep = asked
        .items
        .iter()
        .position(|item| item == "Protect from Cleanup");
    assert_eq!(
        send(&mut grid, Event::Menu(keep)),
        [Command::Keep(vec![5], true)]
    );
}

#[test]
fn the_top_row_has_the_filters_or_only_what_can_be_done() {
    let mut grid = window(vec![
        local(5),
        entry(Key::Local(4), true),
        cloud("cloud123"),
    ]);
    let words = ["Filter", "Copy", "Download", "Upload", "Copy Link"];
    let mut shown = |ticked: &[usize]| {
        key(&mut grid, Pressed::Escape, PLAIN);
        for index in ticked {
            click(&mut grid, *index, COMMAND);
        }
        words.map(|word| is_said(&mut grid, word))
    };
    assert_eq!(shown(&[]), [true, false, false, false, false]);
    assert_eq!(shown(&[0]), [false, true, false, true, false]);
    assert_eq!(shown(&[1]), [false, true, false, false, true]);
    assert_eq!(shown(&[2]), [false, false, true, false, true]);
    shown(&[0, 1, 2]);
    for word in ["Copy 2", "Download 1", "Upload 1", "Copy Links 2"] {
        assert!(is_said(&mut grid, word), "{word}");
    }
}

#[test]
fn on_focus_what_is_due_is_counted_again_and_an_ended_link_is_told() {
    let now = now();
    let due = |at: u64| Entry {
        due: Some((at, String::new())),
        ..local(5)
    };
    let mut grid = window(vec![due(now + SAFE_MS + 40)]);
    assert!(!is_said(&mut grid, "1 ending soon"));
    std::thread::sleep(std::time::Duration::from_millis(50));
    let focus = |grid: &mut Library| send(grid, Event::Focus(true));
    assert_eq!(focus(&mut grid), [Command::Focused { stale: false }]);
    assert!(is_said(&mut grid, "1 ending soon"));
    let ended = Entry {
        ends: Some(now),
        ..entry(Key::Local(5), true)
    };
    grid.replace(vec![ended]);
    assert_eq!(focus(&mut grid), [Command::Focused { stale: true }]);
}

#[test]
fn days_have_short_names_also_when_the_clock_changes() {
    const HOUR: u64 = 60 * 60 * 1000;
    // Hours of the days before today, which has begun half an hour ago.
    let names = |yesterday: u64| {
        let now = 100 * HOUR + HOUR / 2;
        let date = move |at: u64| {
            let day = match (now - at) / HOUR {
                0 => "Fri, Jan 1, 2027",
                ago if ago <= yesterday => "Thu, Dec 31, 2026",
                _ => "Wed, Dec 30, 2026",
            };
            day.to_owned()
        };
        day_names(now, date)
    };
    for hours in [23, 24, 25] {
        let name = names(hours);
        assert_eq!(name("Fri, Jan 1, 2027".into()), "Today");
        assert_eq!(name("Thu, Dec 31, 2026".into()), "Yesterday");
        assert_eq!(name("Wed, Dec 30, 2026".into()), "Wed, Dec 30, 2026");
        assert_eq!(name("Sat, Jan 2, 2027".into()), "Sat, Jan 2");
    }
}

#[test]
fn nothing_out_of_sight_stays_selected() {
    let mut failed = window(vec![local(2), local(1)]);
    let tracks = HashMap::from([(Key::Local(1), Track::Failed("Upload failed"))]);
    failed.tell(Cloud::Ready, Space::default(), tracks);
    click(&mut failed, 0, PLAIN);
    failed.show_only(5);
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
    // Under a drag over the circles too: the next movement brings nothing back.
    down(&mut grid, tick(0), PLAIN);
    go(&mut grid, at(1));
    escape(&mut grid);
    go(&mut grid, at(0));
    up(&mut grid, at(0), PLAIN);
    assert!(selected(&mut grid).is_empty());
    drag_ticks(&mut grid, 0, 1);
    let cross = grid.deselect_at();
    click_at(&mut grid, cross);
    assert!(selected(&mut grid).is_empty());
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

#[test]
fn a_list_without_the_newer_dates_is_read_and_shown_by_the_date_of_the_upload() {
    let folder = tempfile::tempdir().unwrap();
    let old = r#"{"accountId":"a","serverKey":"s","readAt":9,"serverNow":9,
        "space":{"usedBytes":2,"limitBytes":null},"rows":[{"publicId":"first123",
        "url":"https://example.test/m/first123","fileName":"a.png","contentType":"image/png",
        "sizeBytes":2,"sha256":"","createdAt":5,"expiresAt":90}]}"#;
    fs::write(folder.path().join("list.json"), old).unwrap();
    let list = List::load(folder.path());
    let history = History::open(
        folder.path().join("history"),
        9,
        30,
        |_| Ok(()),
        |_, _| Ok(Vec::new()),
        |_| Ok(PixelSize::default()),
    );
    let day = |_| (String::new(), String::new());
    let all = entries(&history.unwrap(), &list, 9, day, |_| String::new());
    let dates: Vec<_> = all.iter().map(|one| (one.at, one.updated)).collect();
    assert_eq!(dates, [(5, 5)]);
}
