//! The window of the Library.

mod storage;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use storage::Storage;

use super::{
    CleanUp, Cloud, Command, Entry, Key, Kind, Loss, Picture, Place, Thumbnail, size_text,
    space_text,
};
use crate::canvas::{Canvas, Color, Image, Path, Sampling, Stroke, TextMeasure};
use crate::cloud::Space;
use crate::event::{
    Button as PointerButton, DRAG_THRESHOLD, Event, Key as Pressed, Modifiers, View,
};
use crate::geometry::{PixelSize, Point, Rect, Size, Transform};
use crate::history::{Hold, Item as Captured, Revision, SAFE_MS, UploadItem, now};
use crate::keymap::{Keymap, Platform, Scope};
use crate::surface::{Effect, Menu, Surface};
use crate::title::show_label;
use crate::toolbar::icon;
use crate::upload::{Track, Upload};
use crate::widgets::{Button, Dropdown, Face, Scroll, Theme, paint_icon};

const TILE_WIDTH: f64 = 164.0;
const PREVIEW_HEIGHT: f64 = 94.0;
const TILE_HEIGHT: f64 = 120.0;
const ROW_HEIGHT: f64 = 132.0;
const CACHE: usize = 64;
const TOP: f64 = 50.0;
/// Of the buttons in it.
const TOP_ROW: f64 = 11.0;
const FOOT: f64 = 34.0;
const DAY: u64 = 24 * 60 * 60 * 1000;
const SOON: u64 = 7 * DAY;
/// Of the grid, where a run of ticks scrolls it.
const EDGE: f64 = 24.0;
const SCROLL_EVERY: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Copy,
    CopyLink,
    Upload,
    Download,
    Show,
    Delete,
    More,
    Save,
    Keep,
    Browse,
    Cancel,
    DeleteOlder,
    DeleteLinks,
}

/// From the left. Of one capture, `Copy` or `Download` and `Upload` or `CopyLink`.
const ACTS: [Act; 6] = [
    Act::Copy,
    Act::Download,
    Act::Upload,
    Act::CopyLink,
    Act::More,
    Act::Delete,
];
const PLACES: [(Option<Place>, f64); 4] = [
    (None, 34.0),
    (Some(Place::Local), 68.0),
    (Some(Place::Both), 118.0),
    (Some(Place::Cloud), 72.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Only {
    All,
    Of(Kind),
    Soon,
    Failed,
    Kept,
    Older,
}

const ONLY: [(Only, &str); 8] = [
    (Only::All, "All"),
    (Only::Of(Kind::Screenshot), "Screenshots"),
    (Only::Of(Kind::Video), "Videos"),
    (Only::Of(Kind::Gif), "GIFs"),
    (Only::Soon, "Ending soon"),
    (Only::Failed, "Failed"),
    (Only::Kept, "Protected"),
    (Only::Older, "Older links"),
];
const ENDING: usize = 4;
const FAILED: usize = 5;

/// The order of the cards, with all that depends on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sort {
    Newest,
    Updated,
    Largest,
}

/// The last group of the same list.
const SORTS: [(Sort, &str); 3] = [
    (Sort::Newest, "Newest first"),
    (Sort::Updated, "Recently updated"),
    (Sort::Largest, "Largest first"),
];

impl Sort {
    /// The highest is first; equal ones stay as in `Library::all`.
    fn rank(self, entry: &Entry) -> u64 {
        match self {
            Self::Newest => entry.at,
            Self::Updated => entry.updated,
            Self::Largest => entry.bytes,
        }
    }

    /// Cards in a row with the same one are under it.
    fn heading(self, entry: &Entry) -> &str {
        match self {
            Self::Newest => &entry.day,
            _ => SORTS[self as usize].1,
        }
    }

    /// The words of a card; an alarm takes the place of the second.
    fn words(self, entry: &Entry) -> [String; 2] {
        let size = size_text(entry.bytes);
        match self {
            Self::Newest => [entry.time.clone(), size],
            Self::Updated => [entry.updated_date.clone(), size],
            Self::Largest => [size, entry.date.clone()],
        }
    }
}

fn mark(place: Place) -> &'static str {
    match place {
        Place::Local => "mark.local",
        Place::Both => "mark.both",
        Place::Cloud => "mark.cloud",
    }
}

fn place_name(place: Place) -> &'static str {
    match place {
        Place::Local => "Local",
        Place::Both => "Cloud + Local",
        Place::Cloud => "Cloud",
    }
}

fn days(left: u64) -> u64 {
    left.div_ceil(DAY).max(1)
}

/// What ends within a week, in days.
fn ending(entry: &Entry, now: u64) -> Option<(&'static str, u64)> {
    let within = |at: u64| Some(at.saturating_sub(now)).filter(|left| *left <= SOON);
    let (link, due) = (
        entry.ends.and_then(within),
        entry.due.as_ref().and_then(|(at, _)| within(*at)),
    );
    let (what, left) = match (entry.place(), link, due) {
        (Place::Cloud | Place::Both, Some(left), _) => ("Link ends in", left),
        (Place::Local, _, Some(left)) | (Place::Both, None, Some(left)) => ("Cleanup in", left),
        _ => return None,
    };
    Some((what, days(left)))
}

/// All that are here.
fn is_kept(chosen: &[&Entry]) -> bool {
    let mut here = chosen.iter().filter(|entry| entry.is_here());
    here.all(|entry| entry.kept)
}

/// From 80 % of the limit on.
fn nearly_full(space: Space) -> Option<f64> {
    let limit = space.limit.filter(|limit| *limit > 0)?;
    let part = space.used as f64 / limit as f64;
    (part >= 0.8).then_some(part)
}

struct Row {
    top: f64,
    bottom: f64,
    entries: Range<usize>,
}

enum Pull {
    /// Into another application, once `asked`. Without a movement a click.
    Files { asked: bool, toggles: bool },
    /// A click on the bookmark.
    Keep,
    /// Ticks from here to the pointer, or takes them away, beside what was selected.
    Run { before: BTreeSet<Key>, on: bool },
}

struct Press {
    from: Point,
    at: Point,
    /// The list can change under it.
    key: Key,
    pull: Pull,
    moved: bool,
}

impl Press {
    /// `true`: no click any more.
    fn moves(&mut self, at: Point, scale: f64) -> bool {
        let far = (at.x - self.from.x).hypot(at.y - self.from.y) >= scale * DRAG_THRESHOLD;
        self.at = at;
        self.moved |= far;
        self.moved
    }

    fn runs(&self) -> bool {
        matches!(self.pull, Pull::Run { .. })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Done {
    /// To a folder of the person.
    Saved,
    Downloaded,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// The small picture, until the file is here.
    Loading,
    /// Nothing better comes.
    Whole,
    /// The small picture at most.
    Failed,
}

/// A file on the server, larger.
struct Look {
    id: String,
    image: Option<Image>,
    seen: Seen,
    area: Rect,
    buttons: [(Button, Act); 4],
}

const CLOSE: usize = 3;

pub struct Library {
    platform: Platform,
    keys: Rc<Keymap>,
    theme: Theme,
    bounds: Rect,
    viewport: Rect,
    columns: usize,
    scroll: Scroll,
    rows: Vec<Row>,
    /// The newest first.
    all: Vec<Entry>,
    /// Those that fit the filters, in the chosen order.
    shown: Vec<usize>,
    tracks: HashMap<Key, Track>,
    /// Captures with a window, which can hold edits and a trim the Library does not know.
    open: HashSet<u64>,
    cloud: Cloud,
    space: Space,
    loading: bool,
    /// Arrows pressed while loading. Dropped, they would leave another selection to delete.
    early: Vec<(Pressed, Modifiers)>,
    locate: Option<Key>,
    selected: BTreeSet<Key>,
    anchor: Option<Key>,
    focus: Option<Key>,
    pointer: Option<Point>,
    press: Option<Press>,
    /// An `Event::Wake` is due.
    scrolls: bool,
    gesture: u64,
    /// The items another application takes files of.
    dragged: Vec<Hold>,
    /// The small pictures asked for last.
    requested: Vec<Picture>,
    thumbnails: VecDeque<(Picture, Thumbnail)>,
    acts: [Button; ACTS.len()],
    place: Option<Place>,
    places: [Button; PLACES.len()],
    only: Dropdown,
    connect: Button,
    clear: Button,
    deselect: Button,
    /// To the newest first, beside the heading of another order.
    back: Button,
    soon: Button,
    failed: Button,
    /// Of the menu that is open.
    menu: Vec<Act>,
    said: Option<String>,
    /// What that line counts, and how many.
    done: Option<(Done, usize)>,
    look: Option<Look>,
    storage: Option<Storage>,
    manage: Button,
}

impl Library {
    /// Of its window, in points.
    pub const SIZE: Size = Size {
        width: 768.0,
        height: 620.0,
    };
    pub const SMALLEST: Size = Size {
        width: 620.0,
        height: 480.0,
    };

    pub fn fit(room: Size) -> Size {
        Size {
            width: Self::SIZE.width.min(room.width),
            height: Self::SIZE.height.min(room.height - 32.0),
        }
    }

    pub fn new(platform: Platform, keys: Rc<Keymap>) -> Self {
        let plain = |text: &str| Button::new(Face::Plain(text.into()));
        let quiet = |text: &str| Button::new(Face::Quiet(text.into()));
        let names = ONLY.iter().map(|(_, name)| *name);
        let names = names.chain(SORTS.iter().map(|(_, name)| *name));
        let mut only = Dropdown::new(names.map(Into::into).collect(), 0);
        (only.name, only.lines) = (Some("Filter".into()), vec![ENDING, ONLY.len()]);
        only.second = Some(ONLY.len());
        let mut library = Self {
            platform,
            keys,
            theme: Theme::new(View::default()),
            bounds: Rect::default(),
            viewport: Rect::default(),
            columns: 1,
            scroll: Scroll::default(),
            rows: Vec::new(),
            all: Vec::new(),
            shown: Vec::new(),
            tracks: HashMap::new(),
            open: HashSet::new(),
            cloud: Cloud::Off,
            space: Space::default(),
            loading: true,
            early: Vec::new(),
            locate: None,
            selected: BTreeSet::new(),
            anchor: None,
            focus: None,
            pointer: None,
            press: None,
            scrolls: false,
            gesture: 0,
            dragged: Vec::new(),
            requested: Vec::new(),
            thumbnails: VecDeque::new(),
            acts: ACTS.map(|act| match act {
                Act::More => Button::new(Face::Icon(icon("more"))),
                Act::Delete => Button::new(Face::Danger(icon("delete"))),
                _ => plain(""),
            }),
            place: None,
            places: PLACES.map(|_| quiet("")),
            only,
            connect: plain("Connect…"),
            clear: plain("Clear Filters"),
            deselect: Button::new(Face::Icon(icon("close"))),
            back: Button::new(Face::Icon(icon("close"))),
            soon: quiet(""),
            failed: quiet(""),
            menu: Vec::new(),
            said: None,
            done: None,
            look: None,
            storage: None,
            manage: plain("Storage…"),
        };
        library.update_controls();
        library
    }

    pub fn rebind(&mut self, keys: Rc<Keymap>) -> Vec<Effect<Command>> {
        self.keys = keys;
        Vec::new()
    }

    pub fn drag_files(&mut self, gesture: u64, items: Vec<UploadItem>) -> Vec<Effect<Command>> {
        let waits = |press: &Press| matches!(press.pull, Pull::Files { asked: true, .. });
        if self.gesture == gesture && self.press.as_ref().is_some_and(waits) {
            // The selection can have changed while they were prepared.
            let ready = items.iter().map(|one| Revision::from(&one.item));
            if self.pulled_files().map(|(files, _)| files) != Some(ready.collect()) {
                return Vec::new();
            }
            let files = items.into_iter().map(|item| (item.file, item.hold));
            let (files, holds) = files.unzip();
            self.dragged = holds;
            return vec![Effect::StartDrag(files)];
        }
        Vec::new()
    }

    pub(super) fn locate(&mut self, id: u64) -> Vec<Effect<Command>> {
        self.locate = Some(Key::Local(id));
        self.early.clear();
        let mut out = Vec::new();
        self.filter(now(), &mut out);
        out
    }

    pub fn replace(&mut self, entries: Vec<Entry>) -> Vec<Effect<Command>> {
        if !self.loading && self.all == entries {
            return Vec::new();
        }
        self.loading = false;
        self.all = entries;
        let mut out = Vec::new();
        self.filter(now(), &mut out);
        let is_there = |look: &mut Look| {
            let key = Key::Cloud(look.id.clone());
            self.all.iter().any(|entry| entry.key == key)
        };
        if self.look.take_if(|look| !is_there(look)).is_some() {
            out.push(Effect::Command(Command::LookAway));
            out.push(Effect::Redraw(self.bounds));
        }
        for (key, modifiers) in std::mem::take(&mut self.early) {
            self.navigate(key, modifiers, &mut out);
        }
        out
    }

    pub fn tell(
        &mut self,
        cloud: Cloud,
        space: Space,
        tracks: HashMap<Key, Track>,
    ) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        if (&self.cloud, self.space, &self.tracks) == (&cloud, space, &tracks) {
            return out;
        }
        let moved_only = (&self.cloud, self.space) == (&cloud, space);
        if self.cloud != cloud && cloud == Cloud::Ready {
            // Small pictures that did not come.
            self.thumbnails.retain(|(_, small)| small.image.is_some());
            self.requested.clear();
        }
        (self.cloud, self.space, self.tracks) = (cloud, space, tracks);
        if self.cloud == Cloud::Off {
            self.place = None;
        }
        if moved_only && self.only() != Only::Failed {
            self.update_controls();
            out.push(Effect::Redraw(self.bounds));
        } else {
            self.filter(now(), &mut out);
        }
        out
    }

    pub fn opened(&mut self, open: HashSet<u64>) -> Vec<Effect<Command>> {
        self.open = open;
        Vec::new()
    }

    /// In the line below the captures.
    pub fn say(&mut self, said: String) -> Vec<Effect<Command>> {
        self.storage = None;
        (self.said, self.done) = (Some(said), None);
        self.update_controls();
        vec![Effect::Redraw(self.bounds)]
    }

    /// One more is downloaded or saved; the count begins again once the line is gone.
    pub fn done(&mut self, what: Done) -> Vec<Effect<Command>> {
        let count = match self.done.filter(|_| self.said.is_some()) {
            Some((last, count)) if last == what => count + 1,
            _ => 1,
        };
        self.done = Some((what, count));
        self.said = Some(match count {
            1 => match what {
                Done::Saved => "Copy saved".into(),
                Done::Downloaded => "Downloaded".into(),
            },
            count => match what {
                Done::Saved => format!("{count} copies saved"),
                Done::Downloaded => format!("{count} downloaded"),
            },
        });
        self.update_controls();
        vec![Effect::Redraw(self.bounds)]
    }

    /// What became of the uploads asked for with one press.
    /// `changed`: uploaded, and edited since.
    pub fn uploaded(
        &mut self,
        done: usize,
        failed: usize,
        changed: usize,
        copied: bool,
    ) -> Vec<Effect<Command>> {
        let links = match (done, copied) {
            (0, _) => None,
            (1, true) => Some("Uploaded · Link copied".into()),
            (1, false) => Some("Uploaded".into()),
            (_, true) => Some(format!("{done} uploaded · Links copied")),
            (_, false) => Some(format!("{done} uploaded")),
        };
        let failed = (failed > 0).then(|| format!("{failed} failed to upload"));
        let changed = (changed > 0).then(|| format!("{changed} changed, link not copied"));
        let said: Vec<_> = links.into_iter().chain(changed).chain(failed).collect();
        (self.said, self.done) = (Some(said.join(" · ")), None);
        self.update_controls();
        vec![Effect::Redraw(self.bounds)]
    }

    pub fn thumbnail(
        &mut self,
        size: PixelSize,
        picture: Picture,
        thumbnail: Thumbnail,
    ) -> Vec<Effect<Command>> {
        if size != self.thumbnail_size() || self.cached(&picture).is_some() {
            return Vec::new();
        }
        if !self.wanted().iter().any(|(one, _)| *one == picture) {
            return Vec::new();
        }
        let rows = self.visible_rows();
        let rect = self.rows[rows].iter().find_map(|row| {
            let mut indices = row.entries.clone();
            let index = indices.find(|&index| self.picture(index) == picture)?;
            Some(self.cell(row, index))
        });
        let rect = rect.filter(|_| self.storage.is_none());
        self.trim_cache(1);
        self.thumbnails.push_back((picture, thumbnail));
        vec![Effect::Redraw(rect.unwrap_or(self.bounds))]
    }

    pub fn looked(&mut self, id: &str, image: Option<Image>, seen: Seen) -> Vec<Effect<Command>> {
        let Some(look) = self.look.as_mut().filter(|look| look.id == id) else {
            return Vec::new();
        };
        look.image = image.or(look.image.take());
        look.seen = seen;
        let mut out = vec![Effect::Redraw(look.area)];
        if look.image.is_some() {
            let known = self.thumbnails.len();
            let key = Key::Cloud(id.into());
            self.thumbnails
                .retain(|((one, _), small)| *one != key || small.image.is_some());
            if self.thumbnails.len() < known {
                self.requested.clear();
                self.request(&mut out);
            }
        }
        out
    }

    fn entry(&self, index: usize) -> &Entry {
        &self.all[self.shown[index]]
    }

    fn picture(&self, index: usize) -> Picture {
        let entry = self.entry(index);
        (entry.key.clone(), entry.output)
    }

    fn index(&self, key: &Key) -> Option<usize> {
        let mut shown = self.shown.iter();
        shown.position(|&index| self.all[index].key == *key)
    }

    fn is_connected(&self) -> bool {
        self.cloud != Cloud::Off
    }

    /// The server is asked for things only while it answers.
    fn is_online(&self) -> bool {
        matches!(self.cloud, Cloud::Ready | Cloud::Reading)
    }

    fn is_moving(&self, entry: &Entry) -> bool {
        matches!(
            self.tracks.get(&entry.key),
            Some(Track::Waiting | Track::Moving(_))
        )
    }

    fn has_failed(&self, entry: &Entry) -> bool {
        matches!(self.tracks.get(&entry.key), Some(Track::Failed(_)))
    }

    fn only(&self) -> Only {
        ONLY[self.only.chosen].0
    }

    fn sort(&self) -> Sort {
        let picked = self.only.second.unwrap_or(ONLY.len());
        SORTS[picked - ONLY.len()].0
    }

    fn fits(&self, entry: &Entry, only: Only, now: u64) -> bool {
        match only {
            Only::All => true,
            Only::Of(kind) => entry.kind == kind,
            Only::Soon => ending(entry, now).is_some(),
            Only::Failed => self.has_failed(entry),
            Only::Kept => entry.kept,
            Only::Older => !entry.older.is_empty(),
        }
    }

    fn filter(&mut self, now: u64, out: &mut Vec<Effect<Command>>) {
        if let Some(key) = &self.locate
            && let Some(entry) = self.all.iter().find(|entry| entry.key == *key)
            && (self.place.is_some_and(|place| place != entry.place())
                || !self.fits(entry, self.only(), now))
        {
            (self.place, self.only.chosen) = (None, 0);
        }
        let only = self.only();
        let shown = self.all.iter().enumerate().filter(|(_, entry)| {
            self.place.is_none_or(|place| place == entry.place()) && self.fits(entry, only, now)
        });
        let mut shown: Vec<_> = shown.map(|(index, _)| index).collect();
        let sort = self.sort();
        if sort != Sort::Newest {
            shown.sort_by_key(|&index| std::cmp::Reverse(sort.rank(&self.all[index])));
        }
        self.shown = shown;
        let shown: HashSet<_> = self.shown.iter().map(|&at| &self.all[at].key).collect();
        self.selected.retain(|key| shown.contains(key));
        self.focus.take_if(|key| !shown.contains(key));
        self.anchor.take_if(|key| !shown.contains(key));
        self.press.take_if(|press| !shown.contains(&press.key));
        if let Some(Pull::Run { before, .. }) = self.press.as_mut().map(|press| &mut press.pull) {
            before.retain(|key| shown.contains(key));
        }
        self.layout_rows();
        if self.viewport.height > 0.0
            && let Some(index) = self.locate.as_ref().and_then(|key| self.index(key))
        {
            self.locate = None;
            self.press = None;
            self.storage = None;
            if self.look.take().is_some() {
                out.push(Effect::Command(Command::LookAway));
            }
            self.select_only(index);
            self.scroll_to(index, true);
        }
        self.update_controls_at(now);
        self.requested.clear();
        self.request(out);
        out.push(Effect::Redraw(self.bounds));
    }

    #[cfg(test)]
    pub fn deselect_at(&self) -> Point {
        let rect = self.deselect.control.rect;
        Point::new(rect.x + 1.0, rect.y + 1.0)
    }

    #[cfg(test)]
    pub fn show_only(&mut self, only: usize) {
        self.only.chosen = only;
        self.filtered(&mut Vec::new());
    }

    #[cfg(test)]
    pub(crate) fn selection(&self) -> &BTreeSet<Key> {
        &self.selected
    }

    #[cfg(test)]
    pub(crate) fn focused_row_offset(&self, id: u64) -> Option<f64> {
        let key = self.focus.as_ref().filter(|key| **key == Key::Local(id))?;
        let row = self.row(self.index(key)?);
        Some((row.top + row.bottom - self.viewport.height) / 2.0 - self.scroll.offset())
    }

    /// Nothing selected stays out of sight.
    fn filtered(&mut self, out: &mut Vec<Effect<Command>>) {
        self.let_go();
        self.scroll.set(0.0, 0.0, 0.0);
        self.filter(now(), out);
    }

    fn let_go(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.focus = None;
        self.press = None;
    }

    fn layout_rows(&mut self) {
        self.rows.clear();
        let sort = self.sort();
        let mut top = 0.0;
        let mut start = 0;
        while start < self.shown.len() {
            let heading = sort.heading(self.entry(start));
            let count = (start..self.shown.len())
                .take_while(|&index| sort.heading(self.entry(index)) == heading)
                .count();
            let bottom = top + self.theme.px(32.0);
            self.rows.push(Row {
                top,
                bottom,
                entries: start..start,
            });
            top = bottom;
            for row in (start..start + count).step_by(self.columns) {
                let bottom = top + self.theme.px(ROW_HEIGHT);
                let end = (row + self.columns).min(start + count);
                self.rows.push(Row {
                    top,
                    bottom,
                    entries: row..end,
                });
                top = bottom;
            }
            start += count;
        }
        self.scroll
            .set(self.scroll.offset(), top, self.viewport.height);
    }

    fn visible_rows(&self) -> Range<usize> {
        let offset = self.scroll.offset();
        self.rows.partition_point(|row| row.bottom <= offset)
            ..self
                .rows
                .partition_point(|row| row.top < offset + self.viewport.height)
    }

    fn content_height(&self) -> f64 {
        self.rows.last().map_or(0.0, |row| row.bottom)
    }

    fn row(&self, index: usize) -> &Row {
        &self.rows[self.rows.partition_point(|row| row.entries.end <= index)]
    }

    fn chosen(&self) -> Vec<&Entry> {
        let shown = self.shown.iter().map(|&index| &self.all[index]);
        shown
            .filter(|entry| self.selected.contains(&entry.key))
            .collect()
    }

    /// For how many of the selection, and what it asks for. `None`: it does nothing.
    fn command(&self, act: Act) -> Option<(usize, Command)> {
        self.command_for(act, &self.chosen())
    }

    fn command_for(&self, act: Act, chosen: &[&Entry]) -> Option<(usize, Command)> {
        let ids = |fit: &dyn Fn(&Entry) -> bool| -> Vec<u64> {
            let fitting = chosen.iter().filter(|entry| fit(entry));
            fitting
                .filter_map(|entry| Some(entry.revision()?.item))
                .collect()
        };
        let revisions = |fit: &dyn Fn(&Entry) -> bool| -> Vec<Revision> {
            let fitting = chosen.iter().filter(|entry| fit(entry));
            fitting.filter_map(|entry| entry.revision()).collect()
        };
        // Files: all of the selection or none of it.
        let files = || {
            let all = chosen.iter().all(|entry| entry.is_here());
            all.then(|| revisions(&|_| true))
                .filter(|all| !all.is_empty())
        };
        let some = |count: usize, command| (count > 0).then_some((count, command));
        match act {
            Act::Copy => {
                let written = revisions(&Entry::is_here);
                some(written.len(), Command::Copy(written))
            }
            Act::Save => files().map(|all| (all.len(), Command::Save(all))),
            Act::Show => files().map(|all| {
                let ids: Vec<_> = all.iter().map(|one| one.item).collect();
                (ids.len(), Command::Show(ids))
            }),
            Act::CopyLink => {
                let link = |entry: &&Entry| {
                    let (link, _) = entry.link.as_ref()?;
                    Some((entry.revision(), link.clone()))
                };
                let links: Vec<_> = chosen.iter().filter_map(link).collect();
                some(links.len(), Command::CopyLinks(links))
            }
            Act::Upload => {
                let all = revisions(&|entry| {
                    entry.is_here() && entry.link.is_none() && !self.is_moving(entry)
                });
                some(all.len(), Command::Upload(all))
            }
            Act::Download => {
                let fitting = chosen
                    .iter()
                    .filter(|entry| self.is_online() && !self.is_moving(entry));
                let ids = fitting.filter_map(|entry| match &entry.key {
                    Key::Cloud(id) => Some(id.clone()),
                    Key::Local(_) => None,
                });
                let ids: Vec<_> = ids.collect();
                some(ids.len(), Command::Download(ids))
            }
            Act::Keep => {
                let keep = !is_kept(chosen);
                let ids = ids(&|entry| entry.kept != keep);
                some(ids.len(), Command::Keep(ids, keep))
            }
            Act::Browse => match chosen {
                [entry] => {
                    let (link, _) = entry.link.as_ref()?;
                    Some((1, Command::Browse(link.url.clone())))
                }
                _ => None,
            },
            Act::Cancel => {
                let moving = chosen.iter().filter(|entry| self.is_moving(entry));
                let keys: Vec<_> = moving.map(|entry| entry.key.clone()).collect();
                some(keys.len(), Command::Cancel(keys))
            }
            Act::DeleteOlder | Act::DeleteLinks => {
                let older = act == Act::DeleteOlder;
                let here = || chosen.iter().filter(|entry| entry.is_here());
                let links: Vec<Upload> = here()
                    .flat_map(|entry| {
                        let all = entry.links();
                        all.filter(|link| !older || entry.older.contains(link))
                    })
                    .filter(|_| self.is_online())
                    .cloned()
                    .collect();
                // The other act has the very same links.
                if !older && here().all(|entry| entry.link.is_none()) {
                    return None;
                }
                let stays = |entry: &&&Entry| !entry.older.is_empty() && entry.link.is_some();
                let stay = here().filter(|entry| older && stays(entry)).count();
                some(links.len(), Command::DeleteLinks { links, older, stay })
            }
            Act::Delete => {
                let ids = ids(&|_| true);
                let rows = chosen
                    .iter()
                    .filter(|entry| !entry.is_here() && self.is_online());
                let rows: Vec<_> = rows.flat_map(|entry| entry.links()).cloned().collect();
                some(ids.len() + rows.len(), Command::Delete(ids, rows))
            }
            Act::More => None,
        }
    }

    fn delete_asks(&self) -> bool {
        let chosen = self.chosen();
        let Some((_, Command::Delete(ids, rows))) = self.command_for(Act::Delete, &chosen) else {
            return false;
        };
        let here = || chosen.iter().filter(|entry| entry.is_here());
        let loss = Loss {
            linked: here().filter(|entry| entry.linked).count(),
            edits: ids.iter().any(|id| self.open.contains(id)),
            upload: here().any(|entry| self.is_moving(entry)),
            elsewhere: rows.len(),
            ..Loss::default()
        };
        loss.asks(ids.len())
    }

    fn label(&self, act: Act, count: usize) -> String {
        let several = self.selected.len() > 1 && count > 0;
        let counted = |one: &str| match several {
            true => format!("{one} {count}"),
            false => one.into(),
        };
        match act {
            Act::Copy => counted("Copy"),
            Act::CopyLink if several && count > 1 => format!("Copy Links {count}"),
            Act::CopyLink => "Copy Link".into(),
            Act::Upload => counted("Upload"),
            Act::Download => counted("Download"),
            Act::Show => show_label(self.platform).into(),
            Act::Delete if self.delete_asks() => "Delete…".into(),
            Act::Delete => "Delete".into(),
            Act::More => String::new(),
            Act::Save => "Save As…".into(),
            Act::Keep => "Protect from Cleanup".into(),
            Act::Browse => "Open in Browser".into(),
            Act::Cancel => "Cancel Transfer".into(),
            Act::DeleteOlder if count > 1 => "Delete Older Links…".into(),
            Act::DeleteOlder => "Delete Older Link…".into(),
            Act::DeleteLinks if count > 1 => "Delete Links…".into(),
            Act::DeleteLinks => "Delete Link…".into(),
        }
    }

    fn update_controls(&mut self) {
        self.update_controls_at(now());
    }

    fn update_controls_at(&mut self, now: u64) {
        let chosen = self.chosen();
        let counts = ACTS.map(|act| self.command_for(act, &chosen).map_or(0, |(count, _)| count));
        for (index, (act, count)) in ACTS.into_iter().zip(counts).enumerate() {
            let label = self.label(act, count);
            let button = &mut self.acts[index];
            button.control.enabled = match act {
                Act::More => !self.selected.is_empty(),
                _ => count > 0,
            };
            if let Face::Plain(text) = &mut button.face {
                *text = label;
            }
        }
        if let Some(mut look) = self.look.take() {
            let key = Key::Cloud(look.id.clone());
            if let Some(entry) = self.all.iter().find(|entry| entry.key == key) {
                for (button, act) in &mut look.buttons[..CLOSE] {
                    button.control.enabled = self.command_for(*act, &[entry]).is_some();
                }
            }
            self.look = Some(look);
        }
        let ending = |entry: &&Entry| ending(entry, now).is_some();
        let soon = self.all.iter().filter(ending).count();
        let failed = self.all.iter().filter(|entry| self.has_failed(entry));
        let failed = failed.count();
        for (button, (place, _)) in self.places.iter_mut().zip(PLACES) {
            button.selected = self.place == place;
            button.face = match place {
                None => Face::Quiet("All".into()),
                Some(place) => Face::Marked(icon(mark(place)), place_name(place).into()),
            };
        }
        self.soon.face = Face::Alarm(format!("{soon} ending soon"), self.theme.warning());
        self.failed.face = Face::Alarm(format!("{failed} failed"), self.theme.failure());
        let away = matches!(self.cloud, Cloud::Away(_));
        let label = if away { "Try Again" } else { "Connect…" };
        self.connect.face = Face::Plain(label.into());
        self.place_controls(soon, failed);
    }

    /// What is not there has no place.
    fn place_controls(&mut self, soon: usize, failed: usize) {
        let theme = self.theme;
        let px = |n| theme.px(n);
        let row = |x: f64, y: f64, width: f64| Rect::new(px(x), px(y), px(width), px(26.0));
        let there = |on: bool, rect: Rect| if on { rect } else { Rect::default() };
        let end = self.bounds.width / theme.scale - 20.0;
        let several = self.selected.len() > 1;
        let picks = !self.selected.is_empty();
        let mut right = end;
        for (button, act) in self.acts.iter_mut().zip(ACTS).rev() {
            let text = match &button.face {
                Face::Plain(text) => text.chars().count() as f64,
                _ => 0.0,
            };
            let width = match act {
                Act::More | Act::Delete => 33.0,
                Act::Copy if !several => 52.0,
                // The same place for both: nothing moves when the link comes.
                Act::Upload | Act::CopyLink if !several => 80.0,
                _ => text * 6.4 + 22.0,
            };
            let on = button.control.enabled;
            button.control.rect = there(on, row(right - width, TOP_ROW, width));
            if on {
                right -= width + if act == Act::Delete { 16.0 } else { 6.0 };
            }
        }
        self.deselect.control.rect = there(picks, row(15.0, TOP_ROW, 26.0));
        let connected = self.is_connected();
        let mut left = 20.0;
        for (button, (_, width)) in self.places.iter_mut().zip(PLACES) {
            button.control.rect = there(connected && !picks, row(left, TOP_ROW, width));
            left += width;
        }
        self.only.control.rect = there(!picks, row(end - 108.0, TOP_ROW, 108.0));
        let foot = self.bounds.height / theme.scale - FOOT + 4.0;
        self.manage.control.rect = row(end - 77.0, foot, 77.0);
        let away = matches!(self.cloud, Cloud::Away(_));
        let mut right = end - 77.0 - 5.0;
        self.connect.control.rect = if away {
            right -= 82.0;
            row(right, foot, 82.0)
        } else {
            there(!connected && !picks, row(100.0, TOP_ROW, 86.0))
        };
        // Of what is said at the left.
        let long = away || self.said.is_some();
        let room = if long { 400.0 } else { 290.0 };
        for (button, count, text) in [
            (&mut self.failed, failed, 56.0),
            (&mut self.soon, soon, 96.0),
        ] {
            let width = text + 7.0 * f64::from(count.max(1).ilog10());
            // The filter has them too.
            let on = count > 0 && right - width > room;
            button.control.rect = there(on, row(right - width, foot, width));
            if on {
                right -= width + 3.0;
            }
        }
        let is_filtered = self.shown.is_empty() && !self.all.is_empty();
        self.clear.control.rect = if is_filtered {
            let middle = self.bounds.width / theme.scale / 2.0;
            let y = self.bounds.height / theme.scale / 2.0 + 16.0;
            row(middle - 50.0, y, 100.0)
        } else {
            Rect::default()
        };
        if let Some(look) = &mut self.look {
            look.place(&theme, self.bounds);
        }
        self.update_storage();
    }

    /// Only while painted: the heading goes with the cards, and its width is that of the font.
    fn place_back(&mut self, measure: &dyn TextMeasure) {
        let (theme, sort) = (self.theme, self.sort());
        let px = |n| theme.px(n);
        let heading = self.rows.first().filter(|_| sort != Sort::Newest);
        let rect = heading.map(|row| {
            let name = sort.heading(self.entry(row.entries.start));
            let left = self.cell(row, row.entries.start).x + theme.measure(measure, name).width;
            let y = self.viewport.y + px(3.0) - self.scroll.offset();
            Rect::new((left + px(1.0)).round(), y, px(26.0), px(26.0))
        });
        // Not under the top row.
        let rect = rect.filter(|rect| rect.y + px(5.0) >= self.viewport.y);
        self.back.control.rect = rect.unwrap_or_default();
    }

    fn cell(&self, row: &Row, index: usize) -> Rect {
        let px = |value| self.theme.px(value);
        let stride = px(TILE_WIDTH + 12.0);
        let used = stride * self.columns as f64 - px(12.0);
        let left = self.viewport.x + ((self.viewport.width - used) / 2.0).max(0.0).floor();
        Rect::new(
            left + (index - row.entries.start) as f64 * stride,
            self.viewport.y + row.top - self.scroll.offset(),
            px(TILE_WIDTH),
            px(TILE_HEIGHT),
        )
    }

    fn tick(&self, tile: Rect) -> Rect {
        let px = |value| self.theme.px(value);
        Rect::new(tile.x + px(7.0), tile.y + px(7.0), px(20.0), px(20.0))
    }

    /// Around the circle, larger than it.
    fn tick_target(&self, tile: Rect) -> Rect {
        let side = self.theme.px(36.0);
        Rect::new(tile.x, tile.y, side, side)
    }

    /// Of a card with a copy here, opposite the circle.
    fn bookmark(&self, index: usize, tile: Rect) -> Option<(Rect, Rect)> {
        let px = |value| self.theme.px(value);
        let side = px(32.0);
        let target = Rect::new(tile.right() - side, tile.y, side, side);
        let at = Rect::new(
            tile.right() - px(27.0),
            tile.y + px(7.0),
            px(20.0),
            px(20.0),
        );
        self.entry(index).is_here().then_some((at, target))
    }

    /// The name of the button under the pointer that shows none.
    fn hint(&self) -> Option<(String, Rect)> {
        let close = match (&self.look, &self.storage) {
            (Some(look), _) => Some(&look.buttons[CLOSE].0),
            (_, Some(storage)) => Some(storage.close()),
            _ => None,
        };
        let over = |button: &Button| {
            let control = &button.control;
            (control.is_hovered() && control.rect.width > 0.0).then_some(control.rect)
        };
        if let Some(close) = close {
            return Some(("Close".into(), over(close)?));
        }
        if let Some(at) = over(&self.deselect) {
            return Some(("Deselect  Esc".into(), at));
        }
        if let Some(at) = over(&self.back) {
            return Some((format!("{}  Esc", SORTS[0].1), at));
        }
        for (button, act) in self.acts.iter().zip(ACTS) {
            let Some(at) = over(button) else { continue };
            let name = match act {
                Act::More => "More".into(),
                Act::Delete => {
                    let hint = self.keys.hint("library.delete", self.platform);
                    hint.replacen("Delete", &self.label(act, 1), 1)
                }
                _ => continue,
            };
            return Some((name, at));
        }
        let pointer = self.pointer.filter(|_| self.press.is_none())?;
        let (index, tile) = self.hit(pointer)?;
        let (at, target) = self.bookmark(index, tile)?;
        let name = match self.entry(index).kept {
            true => "Protected from cleanup",
            false => "Protect from cleanup",
        };
        target.contains(pointer).then(|| (name.into(), at))
    }

    fn hit(&self, point: Point) -> Option<(usize, Rect)> {
        if !self.viewport.contains(point) {
            return None;
        }
        let y = point.y - self.viewport.y + self.scroll.offset();
        let row = self
            .rows
            .get(self.rows.partition_point(|row| row.bottom <= y))?;
        row.entries
            .clone()
            .map(|index| (index, self.cell(row, index)))
            .find(|(_, tile)| tile.contains(point))
    }

    fn change_view(&mut self, view: View) {
        let scale = self.theme.scale;
        self.theme = Theme::new(view);
        self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
        let px = |n| self.theme.px(n);
        self.viewport = Rect::new(
            px(20.0),
            px(TOP),
            (view.size.width - px(40.0)).max(0.0),
            (view.size.height - px(TOP + FOOT)).max(0.0),
        );
        let columns = ((self.viewport.width + px(12.0)) / px(TILE_WIDTH + 12.0)) as usize;
        self.columns = columns.max(1);
        if scale != view.scale {
            self.thumbnails.clear();
            self.scroll.set(
                self.scroll.offset() * view.scale / scale,
                f64::MAX,
                self.viewport.height,
            );
        }
    }

    fn thumbnail_size(&self) -> PixelSize {
        PixelSize {
            width: self.theme.px(TILE_WIDTH) as u32,
            height: self.theme.px(PREVIEW_HEIGHT) as u32,
        }
    }

    fn cached(&self, picture: &Picture) -> Option<&Thumbnail> {
        self.thumbnails
            .iter()
            .find(|(key, _)| key == picture)
            .map(|(_, thumbnail)| thumbnail)
    }

    /// What is in sight, with its file here.
    fn wanted(&self) -> Vec<(Picture, Option<Captured>)> {
        let rows = self.rows[self.visible_rows()].iter();
        let grid = rows.flat_map(|row| row.entries.clone());
        let all = grid.map(|index| self.entry(index)).chain(self.listed());
        all.map(|entry| ((entry.key.clone(), entry.output), entry.item.clone()))
            .collect()
    }

    fn trim_cache(&mut self, incoming: usize) {
        let wanted = self.wanted();
        let limit = CACHE.max(wanted.len());
        while self.thumbnails.len() + incoming > limit {
            let mut all = self.thumbnails.iter();
            let is_free = |key: &Picture| !wanted.iter().any(|(one, _)| one == key);
            let Some(index) = all.position(|(key, _)| is_free(key)) else {
                break;
            };
            self.thumbnails.remove(index);
        }
    }

    fn request(&mut self, out: &mut Vec<Effect<Command>>) {
        let mut pictures = self.wanted();
        let asked: Vec<_> = pictures
            .iter()
            .map(|(picture, _)| picture.clone())
            .collect();
        if asked == self.requested {
            return;
        }
        self.requested = asked;
        self.trim_cache(0);
        pictures.retain(|(picture, _)| self.cached(picture).is_none());
        let size = self.thumbnail_size();
        out.push(Effect::Command(Command::Thumbnails(size, pictures)));
    }

    fn select_only(&mut self, index: usize) {
        let key = self.entry(index).key.clone();
        self.selected = BTreeSet::from([key.clone()]);
        self.anchor = Some(key.clone());
        self.focus = Some(key);
    }

    fn select_to(&mut self, index: usize, beside: bool) {
        let anchor = self.anchor.as_ref().and_then(|key| self.index(key));
        let anchor = anchor.unwrap_or(index);
        if !beside {
            self.selected.clear();
        }
        self.add_run(anchor, index);
        self.anchor = Some(self.entry(anchor).key.clone());
        self.focus = Some(self.entry(index).key.clone());
    }

    fn add_run(&mut self, from: usize, to: usize) {
        self.set_run(from, to, true);
    }

    fn set_run(&mut self, from: usize, to: usize, on: bool) {
        for index in from.min(to)..=from.max(to) {
            let key = self.entry(index).key.clone();
            if on {
                self.selected.insert(key);
            } else {
                self.selected.remove(&key);
            }
        }
    }

    fn navigate(&mut self, key: Pressed, modifiers: Modifiers, out: &mut Vec<Effect<Command>>) {
        if self.loading {
            self.early.push((key, modifiers));
            return;
        }
        let Some(last) = self.shown.len().checked_sub(1) else {
            return;
        };
        let index = self.focus.as_ref().and_then(|key| self.index(key));
        let target = index.map_or(0, |index| match key {
            Pressed::ArrowLeft => index.saturating_sub(1),
            Pressed::ArrowRight => (index + 1).min(last),
            _ => {
                let at = self.rows.partition_point(|row| row.entries.end <= index);
                let row = &self.rows[at];
                let target = if key == Pressed::ArrowUp {
                    self.rows[..at]
                        .iter()
                        .rev()
                        .find(|row| !row.entries.is_empty())
                } else {
                    self.rows[at + 1..]
                        .iter()
                        .find(|row| !row.entries.is_empty())
                };
                target.map_or(index, |target| {
                    (target.entries.start + index - row.entries.start).min(target.entries.end - 1)
                })
            }
        });
        if modifiers.shift {
            self.select_to(target, false);
        } else {
            self.select_only(target);
        }
        self.scroll_to(target, false);
        self.request(out);
        out.push(Effect::Redraw(self.bounds));
    }

    fn scroll_to(&mut self, index: usize, centre: bool) {
        let row = self.row(index);
        let offset = self.scroll.offset();
        let next = if centre {
            (row.top + row.bottom - self.viewport.height) / 2.0
        } else if row.top < offset {
            row.top
        } else {
            offset.max(row.bottom - self.viewport.height)
        };
        self.scroll
            .set(next, self.content_height(), self.viewport.height);
    }

    fn pressed(&mut self, at: Point, clicks: u32, modifiers: Modifiers) -> Option<Command> {
        self.gesture += 1;
        let Some((index, tile)) = self.hit(at) else {
            self.let_go();
            return None;
        };
        let toggles = match self.platform {
            Platform::Mac => modifiers.meta,
            Platform::Windows | Platform::Linux => modifiers.control,
        };
        let on_tick = self.tick_target(tile).contains(at);
        let bookmark = self.bookmark(index, tile);
        let on_keep = bookmark.is_some_and(|(_, target)| target.contains(at));
        if modifiers.shift && !on_keep {
            self.select_to(index, toggles);
            return None;
        }
        if clicks == 2 && !toggles && !on_tick && !on_keep {
            return self.open(index);
        }
        let key = self.entry(index).key.clone();
        let pull = if on_keep {
            Pull::Keep
        } else if on_tick {
            Pull::Run {
                before: self.selected.clone(),
                on: !self.selected.contains(&key),
            }
        } else {
            Pull::Files {
                asked: false,
                toggles,
            }
        };
        self.press = Some(Press {
            from: at,
            at,
            key,
            pull,
            moved: false,
        });
        self.run();
        None
    }

    /// On the release: a drag of a card leaves the selection as it is.
    fn clicked(&mut self, key: Key, toggles: bool) {
        if !toggles {
            self.selected = BTreeSet::from([key.clone()]);
        } else if !self.selected.remove(&key) {
            self.selected.insert(key.clone());
        }
        self.anchor = Some(key.clone());
        self.focus = Some(key);
    }

    fn pulled(&mut self, at: Point, out: &mut Vec<Effect<Command>>) -> Option<Command> {
        let press = self.press.as_mut()?;
        if !press.moves(at, self.theme.scale) {
            return None;
        }
        match press.pull {
            Pull::Keep | Pull::Files { asked: true, .. } => None,
            Pull::Files { .. } => self.drag(out),
            Pull::Run { .. } => {
                self.run();
                if !self.scrolls && self.scroll_step() != 0.0 {
                    self.scrolls = true;
                    out.push(Effect::WakeAfter(SCROLL_EVERY));
                }
                None
            }
        }
    }

    /// Of the pressed card, or of all selected when it is one of them; and how many cards that is.
    /// `None`: some are not written yet.
    fn pulled_files(&self) -> Option<(Vec<Revision>, usize)> {
        let key = &self.press.as_ref()?.key;
        let entries = if self.selected.contains(key) {
            self.chosen()
        } else {
            vec![self.entry(self.index(key)?)]
        };
        let here = entries.iter().filter(|entry| entry.is_here());
        let files = here.filter_map(|entry| entry.revision());
        Some((files.collect(), entries.len()))
    }

    /// Asked again with the next movement until all are written.
    fn drag(&mut self, out: &mut Vec<Effect<Command>>) -> Option<Command> {
        let (files, count) = self.pulled_files()?;
        let said = match (files.len(), count) {
            (0, _) => Some("Download from Cloud first".into()),
            (some, all) if some < all => {
                Some(format!("{some} of {all} · {} Cloud only", all - some))
            }
            _ => None,
        };
        if let Pull::Files { asked, .. } = &mut self.press.as_mut()?.pull {
            *asked = true;
        }
        if said.is_some() {
            (self.said, self.done) = (said, None);
            self.update_controls();
            out.push(Effect::Redraw(self.bounds));
        }
        (!files.is_empty()).then_some(Command::Drag(self.gesture, files))
    }

    /// Ticks what lies between the pressed circle and the pointer.
    fn run(&mut self) {
        let Some(Press {
            at,
            key,
            pull: Pull::Run { before, on },
            ..
        }) = &self.press
        else {
            return;
        };
        let (at, key, on) = (*at, key.clone(), *on);
        let Some(from) = self.index(&key) else {
            return;
        };
        let (before, to) = (before.clone(), self.nearest(at, from));
        self.selected = before;
        self.set_run(from, to, on);
        self.anchor = Some(key);
        self.focus = Some(self.entry(to).key.clone());
    }

    /// The card at the pointer, also beside the cards; between two days the one nearer to `from`.
    fn nearest(&self, at: Point, from: usize) -> usize {
        let view = self.viewport;
        let y = at.y.clamp(view.y, (view.bottom() - 1.0).max(view.y));
        let y = y - view.y + self.scroll.offset();
        let row = self.rows.partition_point(|row| row.bottom <= y);
        let row = &self.rows[row.min(self.rows.len() - 1)];
        let first = row.entries.start;
        if row.entries.is_empty() {
            return if from < first { first - 1 } else { first };
        }
        let stride = self.theme.px(TILE_WIDTH + 12.0);
        let column = ((at.x - self.cell(row, first).x) / stride).max(0.0) as usize;
        (first + column).min(row.entries.end - 1)
    }

    /// How far the list goes next under a run of ticks; faster further out.
    fn scroll_step(&self) -> f64 {
        let runs = |press: &&Press| press.moved && press.runs();
        let Some(press) = self.press.as_ref().filter(runs) else {
            return 0.0;
        };
        let (view, edge) = (self.viewport, self.theme.px(EDGE));
        let above = view.y + edge - press.at.y;
        let below = press.at.y - (view.bottom() - edge);
        let step = |depth: f64| (depth / (2.0 * edge)).min(1.0) * self.theme.px(14.0);
        if above > 0.0 {
            -step(above).max(1.0)
        } else if below > 0.0 {
            step(below).max(1.0)
        } else {
            0.0
        }
    }

    fn scroll_run(&mut self, out: &mut Vec<Effect<Command>>) {
        let offset = self.scroll.offset() + self.scroll_step();
        self.scrolls = self
            .scroll
            .set(offset, self.content_height(), self.viewport.height);
        if self.scrolls {
            self.run();
            self.update_controls();
            self.request(out);
            out.push(Effect::Redraw(self.bounds));
            out.push(Effect::WakeAfter(SCROLL_EVERY));
        }
    }

    fn open(&mut self, index: usize) -> Option<Command> {
        // What opens gets the release.
        self.press = None;
        let entry = self.entry(index);
        let id = match &entry.key {
            Key::Local(id) => return Some(Command::Open(*id)),
            Key::Cloud(id) => id.clone(),
        };
        let cached = self.cached(&self.picture(index));
        let image = cached.and_then(|small| small.image.clone());
        let video = entry.kind == Kind::Video;
        let mut look = Look::new(id.clone(), image, video);
        look.place(&self.theme, self.bounds);
        let area = look.picture(&self.theme);
        self.look = Some(look);
        self.update_controls();
        let size = PixelSize {
            width: area.width as u32,
            height: area.height as u32,
        };
        Some(Command::Look(id, size))
    }

    fn open_menu(&mut self, at: Point, out: &mut Vec<Effect<Command>>) {
        const ALL: [Act; 12] = [
            Act::Copy,
            Act::Save,
            Act::Show,
            Act::Keep,
            Act::Upload,
            Act::Download,
            Act::Cancel,
            Act::CopyLink,
            Act::Browse,
            Act::DeleteOlder,
            Act::DeleteLinks,
            Act::Delete,
        ];
        let chosen = self.chosen();
        let acts = ALL
            .iter()
            .filter_map(|&act| Some((act, self.command_for(act, &chosen)?.0)));
        let (acts, items) = acts
            .map(|(act, count)| (act, self.label(act, count)))
            .unzip();
        let acts: Vec<Act> = acts;
        let group = |act: &Act| match act {
            Act::Copy | Act::Save | Act::Show => 0,
            Act::Keep | Act::Upload | Act::Download | Act::Cancel => 1,
            Act::Delete => 3,
            _ => 2,
        };
        let starts = |index: &usize| group(&acts[*index]) != group(&acts[index - 1]);
        let lines = (1..acts.len()).filter(starts).collect();
        let keep = acts.iter().position(|act| *act == Act::Keep);
        let checked = keep.filter(|_| is_kept(&chosen)).into_iter().collect();
        self.menu = acts;
        out.push(Effect::Menu(Menu {
            at,
            items,
            checked,
            lines,
        }));
    }

    /// What somebody should know, in place of the second words of the card.
    fn alarm(&self, entry: &Entry, now: u64) -> Option<(String, Color)> {
        let theme = &self.theme;
        match self.tracks.get(&entry.key) {
            Some(Track::Waiting) => return Some(("Waiting…".into(), theme.lit())),
            Some(Track::Moving(done)) => {
                let what = if entry.is_here() {
                    "Uploading"
                } else {
                    "Downloading"
                };
                return Some((format!("{what} {:.0}%", done * 100.0), theme.lit()));
            }
            Some(Track::Failed(_)) => {
                let what = if entry.is_here() {
                    "Upload failed"
                } else {
                    "Download failed"
                };
                return Some((what.into(), theme.failure()));
            }
            None => {}
        }
        if !entry.older.is_empty() {
            return Some(("Older link live".into(), theme.warning()));
        }
        if let Some((what, days)) = ending(entry, now) {
            return Some((format!("{what} {days}d"), theme.warning()));
        }
        let is_ended = entry.ended && entry.place() == Place::Local;
        is_ended.then(|| ("Link expired".into(), theme.secondary))
    }

    /// The longer one first.
    fn details(&self) -> [String; 2] {
        let chosen = self.chosen();
        let bytes: u64 = chosen.iter().map(|entry| entry.bytes).sum();
        let count = format!("{} selected", chosen.len());
        let mut more = String::new();
        if let [entry] = chosen[..] {
            if let Some(Track::Failed(why)) = self.tracks.get(&entry.key) {
                let what = self
                    .alarm(entry, now())
                    .map_or(String::new(), |(what, _)| what);
                return [format!("{what} · {why}"), (*why).into()];
            }
            if let Some((_, day)) = &entry.link {
                more.push_str(&format!(" · Link ends {day}"));
            }
            if entry.kept {
                more.push_str(" · Protected");
            } else if let Some((_, day)) = &entry.due {
                more.push_str(&format!(" · Local until {day}"));
            }
        }
        [
            format!("{count} · {}{more}", size_text(bytes)),
            format!("{count}{more}"),
        ]
    }

    fn paint_top(&self, canvas: &mut dyn Canvas) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        let bar = Rect {
            height: px(TOP - 1.0),
            ..self.bounds
        };
        canvas.fill(&Path::rect(bar), theme.bar_top());
        let line = Rect {
            y: bar.bottom() - px(1.0),
            height: px(1.0),
            ..bar
        };
        canvas.fill(&Path::rect(line), theme.edge());
        let middle = px(TOP_ROW + 13.0);
        if !self.selected.is_empty() {
            self.deselect.paint(canvas, theme);
            let acts = self.acts.iter().zip(ACTS);
            let acts = acts.filter(|(button, _)| button.control.enabled);
            let mut end = self.bounds.width;
            for (button, act) in acts {
                if matches!(act, Act::More | Act::Delete) {
                    theme.group(canvas, button.control.rect);
                }
                button.paint(canvas, theme);
                end = end.min(button.control.rect.x);
            }
            let left = px(47.0);
            let room = Rect::new(left, 0.0, (end - px(10.0) - left).max(0.0), bar.height);
            let [long, short] = self.details();
            let fits = theme.measure(canvas, &long).width <= room.width;
            canvas.save();
            canvas.clip(&Path::rect(room));
            let said = if fits { long } else { short };
            theme.text(canvas, &said, left, middle, theme.text);
            canvas.restore();
            return;
        }
        if self.is_connected() {
            let [first, .., last] = &self.places;
            let group = crate::document::union(first.control.rect, last.control.rect);
            theme.group(canvas, group);
            for button in &self.places {
                button.paint(canvas, theme);
            }
        } else {
            theme.text(canvas, "Local only", px(24.0), middle, theme.text);
            self.connect.paint(canvas, theme);
        }
        self.only.paint(canvas, theme);
    }

    fn paint_foot(&self, canvas: &mut dyn Canvas) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        let foot = Rect::new(
            0.0,
            self.bounds.height - px(FOOT),
            self.bounds.width,
            px(FOOT),
        );
        canvas.fill(&Path::rect(foot), theme.bar_top());
        let line = Rect {
            height: px(1.0),
            ..foot
        };
        canvas.fill(&Path::rect(line), theme.edge());
        let middle = foot.y + foot.height / 2.0;
        self.manage.paint(canvas, theme);
        for button in [&self.connect, &self.soon, &self.failed] {
            if button.control.rect.y >= foot.y {
                button.paint(canvas, theme);
            }
        }
        if let Some(said) = &self.said {
            return theme.text(canvas, said, px(20.0), middle, theme.text);
        }
        let here = self.all.iter().filter(|entry| entry.is_here());
        let here: u64 = here.map(|entry| entry.bytes + entry.undo).sum();
        let mut left = px(20.0);
        let mut total = |canvas: &mut dyn Canvas, mark: &str, text: &str| {
            let side = px(16.0);
            let at = Rect::new(left, (middle - side / 2.0).round(), side, side);
            paint_icon(canvas, &icon(mark), at, theme.secondary);
            left += side + px(5.0);
            theme.text(canvas, text, left, middle, theme.secondary);
            left += theme.measure(canvas, text).width + px(14.0);
        };
        total(canvas, "mark.local", &format!("{} local", size_text(here)));
        let stored = format!("{} in Cloud", space_text(self.space));
        match &self.cloud {
            Cloud::Off => {}
            Cloud::Reading => total(canvas, "mark.cloud", "Syncing…"),
            Cloud::Ready => {
                total(canvas, "mark.cloud", &stored);
                if let Some(part) = nearly_full(self.space) {
                    let bar = Rect::new(left, middle - px(2.0), px(64.0), px(4.0));
                    let next = [&self.soon, &self.failed, &self.manage];
                    let next = next.map(|button| button.control.rect);
                    if next
                        .iter()
                        .all(|next| next.width == 0.0 || bar.right() < next.x)
                    {
                        self.paint_bar(canvas, bar, part);
                    }
                }
            }
            Cloud::Away(since) => {
                let text = match since {
                    Some(since) => format!("{stored} · Offline ({since})"),
                    None => "Cannot reach the server".into(),
                };
                total(canvas, "mark.cloud", &text);
            }
        }
    }

    fn paint_bar(&self, canvas: &mut dyn Canvas, bar: Rect, part: f64) {
        let theme = &self.theme;
        let radius = bar.height / 2.0;
        canvas.fill(&Path::rounded_rect(bar, radius), theme.edge());
        let color = if part >= 1.0 {
            theme.failure()
        } else {
            theme.warning()
        };
        let width = bar.width * part.min(1.0);
        canvas.fill(&Path::rounded_rect(Rect { width, ..bar }, radius), color);
    }

    fn paint_tile(&self, canvas: &mut dyn Canvas, index: usize, tile: Rect, now: u64) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        let entry = self.entry(index);
        let selected = self.selected.contains(&entry.key);
        let shape = Path::rounded_rect(tile, px(7.0));
        canvas.fill(&shape, theme.panel);
        let edge = Stroke {
            width: 1.0,
            dash: None,
        };
        canvas.stroke(&shape, edge, theme.edge());
        let preview = Rect {
            height: px(PREVIEW_HEIGHT),
            ..tile
        };
        let small = self.cached(&self.picture(index));
        canvas.save();
        canvas.clip(&shape);
        if let Some(image) = small.and_then(|small| small.image.as_ref()) {
            canvas.image(image, inside(image, preview), Sampling::Smooth);
        } else {
            canvas.fill(&Path::rect(preview), theme.secondary.with_alpha(22));
        }
        canvas.restore();
        let badge = match entry.kind {
            Kind::Screenshot => None,
            Kind::Gif => Some("GIF"),
            Kind::Video => Some(small.and_then(|s| s.duration.as_deref()).unwrap_or("Video")),
        };
        if let Some(text) = badge {
            let width = theme.measure(canvas, text).width + px(12.0);
            let x = preview.right() - px(6.0) - width;
            let room = Rect::new(x, preview.bottom() - px(24.0), width, px(18.0));
            let ground = Color::BLACK.with_alpha(170);
            canvas.fill(&Path::rounded_rect(room, px(4.0)), ground);
            let middle = room.y + room.height / 2.0;
            theme.text(canvas, text, room.x + px(6.0), middle, Color::WHITE);
        }
        let x = tile.x + px(9.0);
        let middle = preview.bottom() + px(13.0);
        let [first, second] = self.sort().words(entry);
        theme.text(canvas, &first, x, middle, theme.text);
        let x = x + theme.measure(canvas, &first).width + px(6.0);
        let alarm = self.alarm(entry, now);
        let (words, color) = alarm.unwrap_or((second, theme.secondary));
        theme.text(canvas, &words, x, middle, color);
        let side = px(16.0);
        let y = (middle - side / 2.0).round();
        let at = Rect::new(tile.right() - px(7.0) - side, y, side, side);
        let place = entry.place();
        // Longer words say themselves that it is on its way.
        let has_room = x + theme.measure(canvas, &words).width <= at.x;
        if place != Place::Local && has_room {
            paint_icon(canvas, &icon(mark(place)), at, theme.lit());
        }
        let press = self.press.as_ref();
        let runs = press.is_some_and(Press::runs);
        let hovered = self
            .pointer
            .is_some_and(|at| self.hit(at).is_some_and(|one| one.0 == index));
        if runs || !self.selected.is_empty() || hovered {
            self.paint_tick(canvas, self.tick(tile), selected);
        }
        if let Some((at, _)) = self.bookmark(index, tile).filter(|_| hovered || entry.kept) {
            self.paint_bookmark(canvas, at, entry.kept);
        }
        if selected {
            let focused = self.focus.as_ref() == Some(&entry.key);
            let width = px(if focused { 2.0 } else { 1.0 });
            canvas.stroke(&shape, Stroke { width, dash: None }, theme.accent);
        }
    }

    fn paint_bookmark(&self, canvas: &mut dyn Canvas, at: Rect, kept: bool) {
        self.paint_disc(canvas, at, Color::BLACK.with_alpha(90));
        let (lines, inner) = (icon("keep"), at.inset(self.theme.px(3.0)));
        if kept {
            canvas.save();
            canvas.transform(Transform::map(Rect::new(0.0, 0.0, 16.0, 16.0), inner));
            canvas.fill(&lines, Color::WHITE);
            canvas.restore();
        }
        paint_icon(canvas, &lines, inner, Color::WHITE);
    }

    fn paint_tick(&self, canvas: &mut dyn Canvas, at: Rect, on: bool) {
        let ground = if on {
            self.theme.accent
        } else {
            Color::BLACK.with_alpha(90)
        };
        self.paint_disc(canvas, at, ground);
        if on {
            let inner = at.inset(self.theme.px(3.0));
            paint_icon(canvas, &icon("mark.tick"), inner, Color::WHITE);
        }
    }

    fn paint_disc(&self, canvas: &mut dyn Canvas, at: Rect, ground: Color) {
        let theme = &self.theme;
        let round = Path::ellipse(at);
        canvas.fill(&round, ground);
        let line = Stroke {
            width: theme.px(1.0),
            dash: None,
        };
        canvas.stroke(&round, line, Color::WHITE.with_alpha(200));
    }

    fn paint_look(&self, canvas: &mut dyn Canvas, look: &Look) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        let key = Key::Cloud(look.id.clone());
        let Some(entry) = self.all.iter().find(|entry| entry.key == key) else {
            return;
        };
        canvas.fill(&Path::rect(self.bounds), Color::BLACK.with_alpha(110));
        theme.float(canvas, look.area);
        let left = look.area.x + px(20.0);
        let title = format!("{} at {}", entry.day, entry.time);
        theme.text(canvas, &title, left, look.area.y + px(24.0), theme.text);
        let room = look.picture(theme);
        canvas.fill(&Path::rect(room), theme.backing);
        if let Some(image) = &look.image {
            canvas.image(image, inside(image, room), Sampling::Smooth);
        }
        let mut said = size_text(entry.bytes);
        if let Some((_, day)) = &entry.link {
            said.push_str(&format!(" · Link ends {day}"));
        }
        match (self.tracks.get(&key), look.seen) {
            (Some(Track::Failed(why)), _) => said.push_str(&format!(" · {why}")),
            (Some(_), _) => said.push_str(" · Downloading…"),
            (None, Seen::Whole) => {}
            (None, _) if !self.is_online() => said.push_str(" · Offline (preview only)"),
            (None, Seen::Loading) => said.push_str(" · Loading…"),
            (None, Seen::Failed) => said.push_str(" · Could not load (preview only)"),
        }
        let y = room.bottom() + px(18.0);
        theme.text(canvas, &said, left, y, theme.secondary);
        for (button, _) in &look.buttons {
            button.paint(canvas, theme);
        }
    }

    fn look_event(&mut self, event: &Event, out: &mut Vec<Effect<Command>>) {
        let key = self.look.as_ref().map(|look| Key::Cloud(look.id.clone()));
        let entry = self
            .all
            .iter()
            .find(|entry| Some(&entry.key) == key.as_ref());
        let entry = entry.cloned();
        let (Some(look), Some(entry)) = (&mut self.look, entry) else {
            return;
        };
        let mut pressed = None;
        for (index, (button, act)) in look.buttons.iter_mut().enumerate() {
            if button.event(event, out) {
                pressed = Some((index, *act));
            }
        }
        let leaves = match *event {
            Event::KeyDown {
                key: Pressed::Escape,
                repeat: false,
                ..
            } => true,
            Event::PointerDown { at, .. } => !look.area.contains(at),
            _ => false,
        };
        if leaves || matches!(pressed, Some((CLOSE, _))) {
            self.look = None;
            out.push(Effect::Command(Command::LookAway));
            out.push(Effect::Redraw(self.bounds));
        } else if let Some((_, act)) = pressed
            && let Some((_, command)) = self.command_for(act, &[&entry])
        {
            out.push(Effect::Command(command));
        }
    }
}

fn inside(image: &Image, room: Rect) -> Rect {
    let size = [image.size.width, image.size.height].map(f64::from);
    let scale = (room.width / size[0]).min(room.height / size[1]);
    let [width, height] = size.map(|side| (side * scale).round());
    Rect::new(
        room.x + (room.width - width) / 2.0,
        room.y + (room.height - height) / 2.0,
        width,
        height,
    )
}

impl Look {
    fn new(id: String, image: Option<Image>, video: bool) -> Self {
        let button = |face: fn(String) -> Face, text: &str| Button::new(face(text.into()));
        let browse = if video {
            "Play in Browser"
        } else {
            "Open in Browser"
        };
        Self {
            id,
            image,
            seen: Seen::Loading,
            area: Rect::default(),
            buttons: [
                (button(Face::Primary, "Download"), Act::Download),
                (button(Face::Plain, "Copy Link"), Act::CopyLink),
                (button(Face::Plain, browse), Act::Browse),
                (Button::new(Face::Icon(icon("close"))), Act::More),
            ],
        }
    }

    fn place(&mut self, theme: &Theme, bounds: Rect) {
        let px = |n| theme.px(n);
        let width = px(540.0).min(bounds.width - px(40.0));
        let height = px(430.0).min(bounds.height - px(24.0));
        let (x, y) = ((bounds.width - width) / 2.0, (bounds.height - height) / 2.0);
        self.area = Rect::new(x.round(), y.round(), width, height);
        let y = self.area.bottom() - px(42.0);
        let mut left = self.area.x + px(20.0);
        for ((button, _), width) in self.buttons.iter_mut().zip([116.0, 84.0, 122.0]) {
            button.control.rect = Rect::new(left, y, px(width), px(28.0));
            left += px(width + 8.0);
        }
        let close = Rect::new(
            self.area.right() - px(38.0),
            self.area.y + px(11.0),
            px(26.0),
            px(26.0),
        );
        self.buttons[CLOSE].0.control.rect = close;
    }

    fn picture(&self, theme: &Theme) -> Rect {
        let px = |n| theme.px(n);
        let Rect {
            x,
            y,
            width,
            height,
        } = self.area;
        Rect::new(
            x + px(20.0),
            y + px(46.0),
            width - px(40.0),
            (height - px(126.0)).max(1.0),
        )
    }
}

impl Surface for Library {
    type Command = Command;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let theme = self.theme;
        let px = |n| theme.px(n);
        canvas.fill(&Path::rect(self.bounds), theme.background);
        self.paint_top(canvas);
        if self.shown.is_empty() {
            let lines = match (self.loading, self.all.is_empty()) {
                (true, _) => ["Loading captures…", ""],
                (false, true) => [
                    "No captures yet.",
                    "Screenshots and recordings appear here.",
                ],
                (false, false) => ["Nothing matches these filters.", ""],
            };
            for (line, y) in lines.iter().zip([0.0, 22.0]) {
                let x = (self.bounds.width - theme.measure(canvas, line).width) / 2.0;
                let y = self.bounds.height / 2.0 + px(y);
                theme.text(canvas, line, x, y, theme.secondary);
            }
            if !self.all.is_empty() {
                self.clear.paint(canvas, &theme);
            }
        }
        let (now, sort) = (now(), self.sort());
        self.place_back(canvas);
        canvas.save();
        canvas.clip(&Path::rect(self.viewport));
        if self.back.control.rect.width > 0.0 {
            self.back.paint(canvas, &theme);
        }
        for (at, row) in self.rows.iter().enumerate() {
            if !self.visible_rows().contains(&at) {
                continue;
            }
            if row.entries.is_empty() {
                let y = self.viewport.y + row.top - self.scroll.offset() + px(16.0);
                let x = self.cell(row, row.entries.start).x;
                let heading = sort.heading(self.entry(row.entries.start));
                theme.text(canvas, heading, x, y, theme.text);
            }
            for index in row.entries.clone() {
                self.paint_tile(canvas, index, self.cell(row, index), now);
            }
        }
        self.scroll
            .paint(canvas, &theme, self.viewport, self.content_height());
        canvas.restore();
        self.paint_foot(canvas);
        if let Some(look) = &self.look {
            self.paint_look(canvas, look);
        }
        if let Some(storage) = &self.storage {
            self.paint_storage(canvas, storage);
        }
        if let Some((text, of)) = self.hint() {
            theme.hint(canvas, &text, of, of, self.bounds);
        }
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let before = self.hint();
        let mut out = self.handle(event);
        if before != self.hint() {
            out.push(Effect::Redraw(self.bounds));
        }
        out
    }
}

impl Library {
    pub(super) fn focused(&mut self, now: u64, out: &mut Vec<Effect<Command>>) {
        let stale = self.all.iter().any(|entry| {
            let ends = |left: u64| entry.ends.is_some_and(|at| at <= now + left);
            let older = entry.older.iter().any(|link| link.expires_at <= now);
            older || ends(0) || entry.safe && ends(SAFE_MS)
        });
        out.push(Effect::Command(Command::Focused { stale }));
        self.filter(now, out);
    }

    fn handle(&mut self, event: &Event) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        let hovered = |library: &Self| Some(library.hit(library.pointer?)?.0);
        let was = hovered(self);
        match *event {
            Event::PointerDown { .. } => self.locate = None,
            Event::PointerMove { at, .. } => self.pointer = Some(at),
            Event::PointerLeave => self.pointer = None,
            _ => {}
        }
        if was != hovered(self) {
            out.push(Effect::Redraw(self.viewport));
        }
        match *event {
            Event::View(view) => {
                self.change_view(view);
                if self.locate.is_some() && !self.loading {
                    self.filter(now(), &mut out);
                    return out;
                }
                self.layout_rows();
                self.update_controls();
                self.requested.clear();
                self.request(&mut out);
                out.push(Effect::Redraw(self.bounds));
                return out;
            }
            Event::Focus(true) => self.focused(now(), &mut out),
            Event::Focus(false) => {
                if self.press.take().is_some_and(|press| press.runs()) {
                    // The empty circles go.
                    out.push(Effect::Redraw(self.viewport));
                }
            }
            Event::Wake => {
                self.scroll_run(&mut out);
                return out;
            }
            Event::Menu(picked) if !self.menu.is_empty() => {
                let acts = std::mem::take(&mut self.menu);
                let act = picked.and_then(|picked| acts.get(picked).copied());
                let command = act.and_then(|act| self.command(act));
                out.extend(command.map(|(_, command)| Effect::Command(command)));
                return out;
            }
            _ => {}
        }
        if self.look.is_some() {
            self.look_event(event, &mut out);
            return out;
        }
        if self.storage.is_some() {
            self.storage_event(event, &mut out);
            return out;
        }
        if matches!(event, Event::PointerDown { .. } | Event::KeyDown { .. })
            && self.said.take().is_some()
        {
            self.update_controls();
            out.push(Effect::Redraw(self.bounds));
        }
        let mut act = None;
        for (button, one) in self.acts.iter_mut().zip(ACTS) {
            if button.event(event, &mut out) {
                act = Some(one);
            }
        }
        if act == Some(Act::More) {
            let more = ACTS.iter().position(|act| *act == Act::More);
            let of = self.acts[more.unwrap_or(0)].control.rect;
            self.open_menu(Point::new(of.x, of.bottom() + self.theme.px(4.0)), &mut out);
            return out;
        }
        let mut filtered = false;
        for (button, (place, _)) in self.places.iter_mut().zip(PLACES) {
            if button.event(event, &mut out) {
                self.place = place;
                filtered = true;
            }
        }
        filtered |= self.only.event(event, &mut out);
        let leaves = matches!(
            event,
            Event::KeyDown {
                key: Pressed::Escape,
                repeat: false,
                ..
            }
        ) && self.sort() != Sort::Newest
            && self.selected.is_empty()
            && self.press.is_none();
        if self.back.event(event, &mut out) || leaves {
            self.only.second = Some(ONLY.len());
            filtered = true;
        }
        for (button, only) in [
            (&mut self.clear, 0),
            (&mut self.soon, ENDING),
            (&mut self.failed, FAILED),
        ] {
            if button.event(event, &mut out) {
                (self.place, self.only.chosen) = (None, only);
                filtered = true;
            }
        }
        if self.deselect.event(event, &mut out) {
            self.let_go();
            self.update_controls();
            out.push(Effect::Redraw(self.bounds));
            return out;
        }
        if self.manage.event(event, &mut out) {
            self.open_storage();
            out.push(Effect::Redraw(self.bounds));
            return out;
        }
        if self.connect.event(event, &mut out) {
            out.push(Effect::Command(match self.is_connected() {
                true => Command::Retry,
                false => Command::Connect,
            }));
        }
        if filtered {
            self.filtered(&mut out);
            return out;
        }
        let before = self.selected.clone();
        let mut command = None;
        match *event {
            Event::Scroll { at, delta, .. } if self.viewport.contains(at) => {
                if self.scroll.set(
                    self.scroll.offset() - delta.y,
                    self.content_height(),
                    self.viewport.height,
                ) {
                    self.request(&mut out);
                    self.run();
                    out.push(Effect::Redraw(self.viewport));
                }
            }
            Event::PointerDown {
                at,
                button: PointerButton::Primary,
                clicks,
                modifiers,
            } if self.viewport.contains(at) => {
                command = self.pressed(at, clicks, modifiers);
                out.push(Effect::Redraw(self.bounds));
            }
            Event::PointerDown {
                at,
                button: PointerButton::Secondary,
                ..
            } => {
                if let Some((index, _)) = self.hit(at) {
                    self.press = None;
                    if !self.selected.contains(&self.entry(index).key) {
                        self.select_only(index);
                    }
                    self.update_controls();
                    out.push(Effect::Redraw(self.bounds));
                    self.open_menu(at, &mut out);
                    return out;
                }
            }
            Event::PointerMove { at, .. } => {
                command = self.pulled(at, &mut out);
            }
            Event::PointerUp {
                at,
                button: PointerButton::Primary,
                ..
            } => {
                // The last movement can be missing.
                let scale = self.theme.scale;
                let press = self.press.as_mut();
                if press.is_some_and(|press| press.at != at && press.moves(at, scale)) {
                    self.run();
                }
                if let Some(press) = self.press.take() {
                    match press.pull {
                        Pull::Files { toggles, .. } if !press.moved => {
                            self.clicked(press.key, toggles);
                        }
                        Pull::Keep if !press.moved => {
                            let entry = self.index(&press.key).map(|index| self.entry(index));
                            let entry =
                                entry.and_then(|entry| self.command_for(Act::Keep, &[entry]));
                            command = entry.map(|(_, command)| command);
                        }
                        _ => {}
                    }
                    out.push(Effect::Redraw(self.bounds));
                }
            }
            Event::DragEnd { .. } => self.dragged.clear(),
            Event::KeyDown {
                key: Pressed::Escape,
                repeat: false,
                ..
            } => {
                // Never the window: what this was meant for can have gone by itself a moment ago.
                self.let_go();
                out.push(Effect::Redraw(self.bounds));
            }
            Event::KeyDown {
                key:
                    key @ (Pressed::ArrowUp
                    | Pressed::ArrowDown
                    | Pressed::ArrowLeft
                    | Pressed::ArrowRight),
                modifiers,
                ..
            } if !(modifiers.meta || modifiers.control || modifiers.alt) => {
                self.navigate(key, modifiers, &mut out);
            }
            Event::KeyDown {
                key: Pressed::KeyA,
                modifiers,
                ..
            } if self.platform.command(modifiers) && !self.shown.is_empty() => {
                self.add_run(0, self.shown.len() - 1);
            }
            Event::KeyDown {
                key: Pressed::Enter | Pressed::NumpadEnter,
                repeat: false,
                modifiers,
                ..
            } if modifiers == Modifiers::default() => {
                let focus = self.focus.as_ref();
                let focus = focus.filter(|key| self.selected.contains(*key));
                let index = focus.and_then(|key| self.index(key));
                command = index.and_then(|index| self.open(index));
                out.push(Effect::Redraw(self.bounds));
            }
            Event::KeyDown {
                key: Pressed::Space,
                modifiers,
                ..
            } if modifiers == Modifiers::default() => {}
            _ => {
                let action = self.keys.lookup(event, Some(Scope::Library));
                act = act.or_else(|| match action?.id {
                    "library.copy" => Some(Act::Copy),
                    "library.link" => Some(Act::CopyLink),
                    "library.delete" => Some(Act::Delete),
                    _ => None,
                });
            }
        }
        if before != self.selected {
            if matches!(event, Event::KeyDown { .. }) {
                self.press = None;
            }
            self.update_controls();
            out.push(Effect::Redraw(self.bounds));
        }
        let command = command.or_else(|| Some(self.command(act?)?.1));
        out.extend(command.map(Effect::Command));
        out
    }
}
