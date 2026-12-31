//! The window of the Library.

mod storage;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use storage::Storage;

use super::{
    CleanUp, Cloud, Command, Entry, Key, Kind, Picture, Place, Thumbnail, size_text, space_text,
};
use crate::canvas::{Canvas, Color, Image, Path, Sampling, Stroke, TextMeasure};
use crate::cloud::Space;
use crate::event::{Button as PointerButton, Event, Key as Pressed, Modifiers, View};
use crate::geometry::{PixelSize, Point, Rect, Size};
use crate::history::{Hold, Revision, UploadItem, now};
use crate::keymap::{Keymap, Platform, Scope};
use crate::surface::{Effect, Menu, Surface};
use crate::title::show_label;
use crate::toolbar::icon;
use crate::upload::{Track, Upload};
use crate::widgets::{Button, Dropdown, Face, Scroll, Theme, paint_icon};

const TILE_WIDTH: f64 = 164.0;
const PREVIEW_HEIGHT: f64 = 94.0;
const TILE_HEIGHT: f64 = 138.0;
const ROW_HEIGHT: f64 = 150.0;
const CACHE: usize = 64;
const TOP: f64 = 92.0;
const FOOT: f64 = 34.0;
const DAY: u64 = 24 * 60 * 60 * 1000;
const SOON: u64 = 7 * DAY;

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
    Release,
    Browse,
    Cancel,
    DeleteOlder,
    DeleteLinks,
}

const ACTS: [(Act, f64); 7] = [
    (Act::Copy, 54.0),
    (Act::CopyLink, 84.0),
    (Act::Upload, 76.0),
    (Act::Download, 92.0),
    (Act::Show, 118.0),
    (Act::Delete, 68.0),
    (Act::More, 32.0),
];
const PLACES: [(Option<Place>, f64); 4] = [
    (None, 56.0),
    (Some(Place::Local), 82.0),
    (Some(Place::Both), 130.0),
    (Some(Place::Cloud), 82.0),
];
const KINDS: [Option<Kind>; 4] = [
    None,
    Some(Kind::Screenshot),
    Some(Kind::Video),
    Some(Kind::Gif),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Only {
    All,
    LastWeek,
    Soon,
    Failed,
    Kept,
    Older,
}

const ONLY: [(Only, &str); 6] = [
    (Only::All, "More filters"),
    (Only::LastWeek, "Last 7 days"),
    (Only::Soon, "Ending soon"),
    (Only::Failed, "Failed"),
    (Only::Kept, "Kept local"),
    (Only::Older, "Older links"),
];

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
        (Place::Local, _, Some(left)) | (Place::Both, None, Some(left)) => ("Local ends in", left),
        _ => return None,
    };
    Some((what, days(left)))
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
    /// Of the selection, into another application.
    Files,
    /// Selects from here to there, beside what was selected.
    Run(BTreeSet<Key>),
}

struct Press {
    at: Point,
    index: usize,
    pull: Pull,
    /// Without a movement it ends the selection of this one.
    lets_go: bool,
    moved: bool,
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
    all: Vec<Entry>,
    /// Those that fit the filters.
    shown: Vec<usize>,
    tracks: HashMap<Key, Track>,
    cloud: Cloud,
    space: Space,
    loading: bool,
    /// Arrows pressed while loading. Dropped, they would leave another selection to delete.
    early: Vec<(Pressed, Modifiers)>,
    selected: BTreeSet<Key>,
    /// A press adds or takes away.
    ticking: bool,
    anchor: Option<Key>,
    focus: Option<Key>,
    hovered: Option<usize>,
    press: Option<Press>,
    gesture: u64,
    /// The items another application takes files of.
    dragged: Vec<Hold>,
    /// The small pictures asked for last.
    requested: Vec<Picture>,
    thumbnails: VecDeque<(Picture, Thumbnail)>,
    acts: [Button; ACTS.len()],
    place: Option<Place>,
    places: [Button; PLACES.len()],
    kinds: Dropdown,
    only: Dropdown,
    connect: Button,
    clear: Button,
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
        let kinds = ["All types", "Screenshots", "Videos", "GIFs"];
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
            cloud: Cloud::Off,
            space: Space::default(),
            loading: true,
            early: Vec::new(),
            selected: BTreeSet::new(),
            ticking: false,
            anchor: None,
            focus: None,
            hovered: None,
            press: None,
            gesture: 0,
            dragged: Vec::new(),
            requested: Vec::new(),
            thumbnails: VecDeque::new(),
            acts: ACTS.map(|_| plain("")),
            place: None,
            places: PLACES.map(|_| quiet("")),
            kinds: Dropdown::new(kinds.map(Into::into).into(), 0),
            only: Dropdown::new(ONLY.map(|(_, name)| name.into()).into(), 0),
            connect: plain("Connect…"),
            clear: plain("Clear Filters"),
            soon: quiet(""),
            failed: quiet(""),
            menu: Vec::new(),
            said: None,
            done: None,
            look: None,
            storage: None,
            manage: plain("Storage & Clean Up…"),
        };
        library.update_controls();
        library
    }

    pub fn rebind(&mut self, keys: Rc<Keymap>) -> Vec<Effect<Command>> {
        self.keys = keys;
        Vec::new()
    }

    pub fn drag_files(&mut self, gesture: u64, items: Vec<UploadItem>) -> Vec<Effect<Command>> {
        if self.gesture == gesture && self.press.as_ref().is_some_and(|press| press.moved) {
            let files = items.into_iter().map(|item| (item.snapshot, item.hold));
            let (files, holds) = files.unzip();
            self.dragged = holds;
            return vec![Effect::StartDrag(files)];
        }
        Vec::new()
    }

    pub fn replace(&mut self, entries: Vec<Entry>) -> Vec<Effect<Command>> {
        if !self.loading && self.all == entries {
            return Vec::new();
        }
        self.loading = false;
        self.press = None;
        self.all = entries;
        let mut out = Vec::new();
        self.filter(&mut out);
        let is_there = |look: &mut Look| {
            let key = Key::Cloud(look.id.clone());
            self.all.iter().any(|entry| entry.key == key)
        };
        if self.look.take_if(|look| !is_there(look)).is_some() {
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
            // Progress comes all the time: it must not end a press.
            self.update_controls();
            out.push(Effect::Redraw(self.bounds));
        } else {
            self.filter(&mut out);
        }
        out
    }

    /// What a clean-up did.
    pub fn cleaned(&mut self, said: String) -> Vec<Effect<Command>> {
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
        vec![Effect::Redraw(look.area)]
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

    /// Whether the menus let it through; the places count what does.
    fn fits(&self, entry: &Entry, only: Only, now: u64) -> bool {
        KINDS[self.kinds.chosen].is_none_or(|kind| kind == entry.kind)
            && match only {
                Only::All => true,
                Only::LastWeek => entry.at.saturating_add(SOON) > now,
                Only::Soon => ending(entry, now).is_some(),
                Only::Failed => self.has_failed(entry),
                Only::Kept => entry.kept,
                Only::Older => !entry.older.is_empty(),
            }
    }

    fn filter(&mut self, out: &mut Vec<Effect<Command>>) {
        let (now, only) = (now(), self.only());
        let shown = self.all.iter().enumerate().filter(|(_, entry)| {
            self.place.is_none_or(|place| place == entry.place()) && self.fits(entry, only, now)
        });
        self.shown = shown.map(|(index, _)| index).collect();
        let mut selected = std::mem::take(&mut self.selected);
        selected.retain(|key| self.index(key).is_some());
        self.selected = selected;
        self.ticking &= !self.selected.is_empty();
        self.focus = self.focus.take().filter(|key| self.index(key).is_some());
        self.anchor = self.anchor.take().filter(|key| self.index(key).is_some());
        self.hovered = None;
        self.press = None;
        self.layout_rows();
        self.update_controls();
        self.requested.clear();
        self.request(out);
        out.push(Effect::Redraw(self.bounds));
    }

    #[cfg(test)]
    pub fn show_only(&mut self, only: usize) {
        self.only.chosen = only;
        self.filtered(&mut Vec::new());
    }

    /// Nothing selected stays out of sight.
    fn filtered(&mut self, out: &mut Vec<Effect<Command>>) {
        self.let_go();
        self.scroll.set(0.0, 0.0, 0.0);
        self.filter(out);
    }

    fn let_go(&mut self) {
        self.selected.clear();
        self.ticking = false;
        self.anchor = None;
        self.focus = None;
    }

    fn layout_rows(&mut self) {
        self.rows.clear();
        let mut top = 0.0;
        let mut start = 0;
        while start < self.shown.len() {
            let day = &self.entry(start).day;
            let count = (start..self.shown.len())
                .take_while(|&index| self.entry(index).day == *day)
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

    fn chosen(&self) -> Vec<&Entry> {
        let all = self.all.iter();
        all.filter(|entry| self.selected.contains(&entry.key))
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
        let is_written = |entry: &Entry| entry.file.is_some();
        // Files: all of the selection or none of it.
        let files = || {
            let all = chosen.iter().all(|entry| is_written(entry));
            all.then(|| revisions(&|_| true))
                .filter(|all| !all.is_empty())
        };
        let some = |count: usize, command| (count > 0).then_some((count, command));
        match act {
            Act::Copy => files().map(|all| (all.len(), Command::Copy(all))),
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
                    is_written(entry) && entry.link.is_none() && !self.is_moving(entry)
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
                let ids = ids(&|entry| !entry.kept);
                some(ids.len(), Command::Keep(ids, true))
            }
            Act::Release => {
                let ids = ids(&|entry| entry.kept);
                some(ids.len(), Command::Keep(ids, false))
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
                let here = chosen.iter().filter(|entry| entry.is_here());
                let links: Vec<Upload> = here
                    .flat_map(|entry| {
                        let all = entry.links();
                        all.filter(|link| !older || entry.older.contains(link))
                    })
                    .filter(|_| self.is_online())
                    .cloned()
                    .collect();
                some(links.len(), Command::DeleteLinks { links, older })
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

    fn label(&self, act: Act, count: usize) -> String {
        let several = self.selected.len() > 1 && count > 0;
        let counted = |one: &str| match several {
            true => format!("{one} {count}"),
            false => one.into(),
        };
        match act {
            Act::Copy => "Copy".into(),
            Act::CopyLink if several && count > 1 => format!("Copy Links {count}"),
            Act::CopyLink => "Copy Link".into(),
            Act::Upload => counted("Upload"),
            Act::Download => counted("Download"),
            Act::Show => show_label(self.platform).into(),
            Act::Delete => "Delete…".into(),
            Act::More => "•••".into(),
            Act::Save => "Save As…".into(),
            Act::Keep => "Keep Local".into(),
            Act::Release => "Stop Keeping".into(),
            Act::Browse => "Open in Browser".into(),
            Act::Cancel => "Cancel Transfer".into(),
            Act::DeleteOlder if count > 1 => "Delete Older Links…".into(),
            Act::DeleteOlder => "Delete Older Link…".into(),
            Act::DeleteLinks if count > 1 => "Delete Links…".into(),
            Act::DeleteLinks => "Delete Link…".into(),
        }
    }

    fn update_controls(&mut self) {
        for (index, (act, _)) in ACTS.into_iter().enumerate() {
            let count = self.command(act).map_or(0, |(count, _)| count);
            let label = self.label(act, count);
            let button = &mut self.acts[index];
            button.face = Face::Plain(label);
            button.control.enabled = match act {
                Act::More => !self.selected.is_empty(),
                _ => count > 0,
            };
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
        let (now, only) = (now(), self.only());
        let mut counts = [0; PLACES.len()];
        let (mut soon, mut failed) = (0, 0);
        for entry in &self.all {
            soon += usize::from(ending(entry, now).is_some());
            failed += usize::from(self.has_failed(entry));
            if self.fits(entry, only, now) {
                for (count, (place, _)) in counts.iter_mut().zip(PLACES) {
                    *count += usize::from(place.is_none_or(|place| place == entry.place()));
                }
            }
        }
        for ((button, count), (place, _)) in self.places.iter_mut().zip(counts).zip(PLACES) {
            button.selected = self.place == place;
            button.face = match place {
                None => Face::Quiet(format!("All {count}")),
                Some(place) => {
                    let text = format!("{} {count}", place_name(place));
                    Face::Marked(icon(mark(place)), text)
                }
            };
        }
        self.soon.face = Face::Quiet(format!("{soon} ending soon"));
        self.failed.face = Face::Quiet(format!("{failed} failed"));
        let away = matches!(self.cloud, Cloud::Away(_));
        let label = if away { "Try Again" } else { "Connect…" };
        self.connect.face = Face::Plain(label.into());
        self.place_controls(soon > 0, failed > 0);
    }

    /// What is not there has no place.
    fn place_controls(&mut self, soon: bool, failed: bool) {
        let theme = self.theme;
        let px = |n| theme.px(n);
        let row = |x: f64, y: f64, width: f64| Rect::new(px(x), px(y), px(width), px(26.0));
        let mut left = 20.0;
        for (button, (_, width)) in self.acts.iter_mut().zip(ACTS) {
            button.control.rect = row(left, 13.0, width);
            left += width + 7.0;
        }
        let connected = self.cloud != Cloud::Off;
        let mut left = 20.0;
        for (button, (_, width)) in self.places.iter_mut().zip(PLACES) {
            button.control.rect = if connected {
                row(left, 55.0, width)
            } else {
                Rect::default()
            };
            left += width;
        }
        let end = self.bounds.width / theme.scale - 20.0;
        self.only.control.rect = row(end - 108.0, 55.0, 108.0);
        self.kinds.control.rect = row(end - 108.0 - 8.0 - 106.0, 55.0, 106.0);
        let foot = self.bounds.height / theme.scale - FOOT + 4.0;
        let free = self.selected.is_empty() && self.said.is_none();
        self.manage.control.rect = row(end - 142.0, foot, 142.0);
        let away = matches!(self.cloud, Cloud::Away(_));
        self.connect.control.rect = match () {
            () if !connected => row(150.0, 55.0, 86.0),
            () if away && free => row(end - 142.0 - 90.0, foot, 82.0),
            () => Rect::default(),
        };
        let mut right = end - 142.0 - 4.0;
        for (button, is_there) in [(&mut self.failed, failed), (&mut self.soon, soon)] {
            // The menu of the filters has them too.
            button.control.rect = if is_there && free && !away && right > 460.0 {
                right -= 100.0;
                row(right, foot, 96.0)
            } else {
                Rect::default()
            };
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
        self.layout_rows();
        self.update_controls();
        self.requested.clear();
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
    fn wanted(&self) -> Vec<(Picture, Option<PathBuf>)> {
        let rows = self.rows[self.visible_rows()].iter();
        let grid = rows.flat_map(|row| row.entries.clone());
        let all = grid.map(|index| self.entry(index)).chain(self.listed());
        let has_picture = |entry: &&Entry| entry.file.is_some() || !entry.is_here();
        all.filter(has_picture)
            .map(|entry| ((entry.key.clone(), entry.output), entry.file.clone()))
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
        for index in from.min(to)..=from.max(to) {
            let key = self.entry(index).key.clone();
            self.selected.insert(key);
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
        self.ticking = self.selected.len() > 1;
        let row = &self.rows[self.rows.partition_point(|row| row.entries.end <= target)];
        let offset = self.scroll.offset();
        let next = if row.top < offset {
            row.top
        } else {
            offset.max(row.bottom - self.viewport.height)
        };
        self.scroll
            .set(next, self.content_height(), self.viewport.height);
        self.request(out);
        out.push(Effect::Redraw(self.bounds));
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
        if modifiers.shift {
            self.select_to(index, toggles);
            self.ticking = true;
            return None;
        }
        let ticks = toggles || self.tick(tile).contains(at);
        if clicks == 2 && !ticks && !self.ticking {
            return self.open(index);
        }
        let key = self.entry(index).key.clone();
        let was = self.selected.contains(&key);
        let before = self.selected.clone();
        self.ticking |= ticks;
        if !self.ticking {
            self.select_only(index);
        } else if !was {
            self.selected.insert(key.clone());
            self.anchor = Some(key.clone());
            self.focus = Some(key);
        }
        let pull = if self.ticking && !was {
            Pull::Run(before)
        } else {
            Pull::Files
        };
        self.press = Some(Press {
            at,
            index,
            pull,
            lets_go: self.ticking && was,
            moved: false,
        });
        None
    }

    fn pulled(&mut self, at: Point) -> Option<Command> {
        let press = self.press.as_ref()?;
        let far = (at.x - press.at.x).hypot(at.y - press.at.y) >= self.theme.px(4.0);
        match &press.pull {
            Pull::Files if press.moved || !far => None,
            Pull::Files => {
                let Some((_, Command::Copy(all))) = self.command(Act::Copy) else {
                    return None;
                };
                self.press.as_mut()?.moved = true;
                Some(Command::Drag(self.gesture, all))
            }
            Pull::Run(before) => {
                let (before, from) = (before.clone(), press.index);
                let (to, _) = self.hit(at)?;
                self.selected = before;
                self.add_run(from, to);
                None
            }
        }
    }

    fn open(&mut self, index: usize) -> Option<Command> {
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
        const ALL: [Act; 13] = [
            Act::Copy,
            Act::Save,
            Act::Show,
            Act::Keep,
            Act::Release,
            Act::Upload,
            Act::Download,
            Act::Cancel,
            Act::CopyLink,
            Act::Browse,
            Act::DeleteOlder,
            Act::DeleteLinks,
            Act::Delete,
        ];
        let acts = ALL
            .iter()
            .filter_map(|&act| Some((act, self.command(act)?.0)));
        let (acts, items) = acts
            .map(|(act, count)| (act, self.label(act, count)))
            .unzip();
        self.menu = acts;
        let checked = None;
        out.push(Effect::Menu(Menu { at, items, checked }));
    }

    /// The second line of a card.
    fn words(&self, entry: &Entry, now: u64) -> (String, Color) {
        let theme = &self.theme;
        match self.tracks.get(&entry.key) {
            Some(Track::Waiting) => return ("Waiting…".into(), theme.lit()),
            Some(Track::Moving(done)) => {
                let what = if entry.is_here() {
                    "Uploading"
                } else {
                    "Downloading"
                };
                return (format!("{what} {:.0}%", done * 100.0), theme.lit());
            }
            Some(Track::Failed(_)) => {
                let what = if entry.is_here() {
                    "Upload failed"
                } else {
                    "Download failed"
                };
                return (what.into(), theme.failure());
            }
            None => {}
        }
        if !entry.older.is_empty() {
            return ("Older link live".into(), theme.warning());
        }
        if let Some((what, days)) = ending(entry, now) {
            return (format!("{what} {days}d"), theme.warning());
        }
        let text = match entry.place() {
            _ if entry.kept => "Kept local",
            Place::Local if entry.ended => "Link expired",
            place => place_name(place),
        };
        (text.into(), theme.secondary)
    }

    fn details(&self) -> String {
        let chosen = self.chosen();
        let bytes: u64 = chosen.iter().map(|entry| entry.bytes).sum();
        let mut said = format!("{} selected · {}", chosen.len(), size_text(bytes));
        if let [entry] = chosen[..] {
            if let Some(Track::Failed(why)) = self.tracks.get(&entry.key) {
                return format!("{} · {why}", self.words(entry, now()).0);
            }
            if let Some((_, day)) = &entry.link {
                said.push_str(&format!(" · Link ends {day}"));
            }
            if entry.kept {
                said.push_str(" · Kept local");
            } else if let Some((_, day)) = &entry.due {
                said.push_str(&format!(" · Local until {day}"));
            }
        }
        said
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
        let said = self.said.clone();
        let said = said.or_else(|| (!self.selected.is_empty()).then(|| self.details()));
        if let Some(said) = said {
            self.manage.paint(canvas, theme);
            return theme.text(canvas, &said, px(20.0), middle, theme.text);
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
                    self.paint_bar(canvas, bar, part);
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
        self.manage.paint(canvas, theme);
        for button in [&self.connect, &self.soon, &self.failed] {
            if button.control.rect.y >= foot.y {
                button.paint(canvas, theme);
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
        theme.text(canvas, &entry.time, x, middle, theme.text);
        let size = size_text(entry.bytes);
        let right = tile.right() - px(9.0) - theme.measure(canvas, &size).width;
        theme.text(canvas, &size, right, middle, theme.secondary);
        let place = entry.place();
        let tint = if place == Place::Local {
            theme.secondary
        } else {
            theme.lit()
        };
        let middle = preview.bottom() + px(31.0);
        let side = px(16.0);
        let at = Rect::new(x, (middle - side / 2.0).round(), side, side);
        paint_icon(canvas, &icon(mark(place)), at, tint);
        let (words, color) = self.words(entry, now);
        canvas.save();
        canvas.clip(&Path::rect(tile.inset(px(4.0))));
        theme.text(canvas, &words, at.right() + px(5.0), middle, color);
        canvas.restore();
        if self.ticking || self.hovered == Some(index) {
            self.paint_tick(canvas, self.tick(tile), selected && self.ticking);
        }
        if selected {
            let focused = self.focus.as_ref() == Some(&entry.key);
            let width = px(if focused { 2.0 } else { 1.0 });
            canvas.stroke(&shape, Stroke { width, dash: None }, theme.accent);
        }
    }

    fn paint_tick(&self, canvas: &mut dyn Canvas, at: Rect, on: bool) {
        let theme = &self.theme;
        let round = Path::ellipse(at);
        let ground = if on {
            theme.accent
        } else {
            Color::BLACK.with_alpha(90)
        };
        canvas.fill(&round, ground);
        let line = Stroke {
            width: theme.px(1.0),
            dash: None,
        };
        canvas.stroke(&round, line, Color::WHITE.with_alpha(200));
        if on {
            let inner = at.inset(theme.px(3.0));
            paint_icon(canvas, &icon("mark.tick"), inner, Color::WHITE);
        }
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
                (button(Face::Quiet, "✕"), Act::More),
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
        let bar = Rect {
            height: px(TOP - 1.0),
            ..self.bounds
        };
        theme.bar(canvas, bar);
        for button in &self.acts {
            button.paint(canvas, &theme);
        }
        if self.is_connected() {
            let [first, .., last] = &self.places;
            let group = crate::document::union(first.control.rect, last.control.rect);
            theme.group(canvas, group);
            for button in &self.places {
                button.paint(canvas, &theme);
            }
        } else {
            let middle = px(55.0) + px(13.0);
            theme.text(canvas, "Local only", px(24.0), middle, theme.text);
            self.connect.paint(canvas, &theme);
        }
        self.kinds.paint(canvas, &theme);
        self.only.paint(canvas, &theme);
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
        let now = now();
        canvas.save();
        canvas.clip(&Path::rect(self.viewport));
        for (at, row) in self.rows.iter().enumerate() {
            if !self.visible_rows().contains(&at) {
                continue;
            }
            if row.entries.is_empty() {
                let y = self.viewport.y + row.top - self.scroll.offset() + px(16.0);
                let x = self.cell(row, row.entries.start).x;
                let day = &self.entry(row.entries.start).day;
                theme.text(canvas, day, x, y, theme.text);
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
    }

    fn event(&mut self, event: &Event, _: &dyn TextMeasure) -> Vec<Effect<Command>> {
        let mut out = Vec::new();
        match *event {
            Event::View(view) => {
                self.change_view(view);
                self.request(&mut out);
                out.push(Effect::Redraw(self.bounds));
                return out;
            }
            Event::Focus(on) => {
                self.press = None;
                if on {
                    out.push(Effect::Command(Command::Focused));
                }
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
        for (button, (one, _)) in self.acts.iter_mut().zip(ACTS) {
            if button.event(event, &mut out) {
                act = Some(one);
            }
        }
        if act == Some(Act::More) {
            let of = self.acts[ACTS.len() - 1].control.rect;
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
        filtered |= self.kinds.event(event, &mut out);
        filtered |= self.only.event(event, &mut out);
        for (button, only) in [
            (&mut self.clear, 0),
            (&mut self.soon, 2),
            (&mut self.failed, 3),
        ] {
            if button.event(event, &mut out) {
                (self.place, self.kinds.chosen, self.only.chosen) = (None, 0, only);
                filtered = true;
            }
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
                    self.hovered = self.hit(at).map(|(index, _)| index);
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
                    if !self.selected.contains(&self.entry(index).key) {
                        self.select_only(index);
                        self.ticking = false;
                    }
                    self.update_controls();
                    out.push(Effect::Redraw(self.bounds));
                    self.open_menu(at, &mut out);
                    return out;
                }
            }
            Event::PointerMove { at, .. } => {
                let hovered = self.hit(at).map(|(index, _)| index);
                if hovered != self.hovered {
                    self.hovered = hovered;
                    out.push(Effect::Redraw(self.viewport));
                }
                command = self.pulled(at);
            }
            Event::PointerLeave if self.hovered.take().is_some() => {
                out.push(Effect::Redraw(self.viewport));
            }
            Event::PointerUp {
                at,
                button: PointerButton::Primary,
                ..
            } => {
                if let Some(press) = self.press.take()
                    && press.lets_go
                    && !press.moved
                    && self.hit(at).is_some_and(|(index, _)| index == press.index)
                {
                    let key = self.entry(press.index).key.clone();
                    self.selected.remove(&key);
                    self.ticking = !self.selected.is_empty();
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
                self.ticking = true;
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
            self.update_controls();
            out.push(Effect::Redraw(self.bounds));
        }
        let command = command.or_else(|| Some(self.command(act?)?.1));
        out.extend(command.map(Effect::Command));
        out
    }
}
