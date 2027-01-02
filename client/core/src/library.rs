//! The captures here and the files of the person on the server, as one list.

pub mod window;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::thread;

use crate::canvas::Image;
use crate::captures::{Answer, Asker, Captures, Question, Shell};
use crate::cloud::{List, Row, Space, fetch};
use crate::document::Document;
use crate::editor::trim::{self, Range, SECOND, Stop, Trim};
use crate::geometry::PixelSize;
use crate::history::writer::Mine;
use crate::history::writer::{Change, Order, local_bytes, small as small_of, weigh};
use crate::history::{
    Freed, History, Hold, Item, Revision, SAFE_MS, UploadItem, now, write_atomic,
};
use crate::keymap::Platform;
use crate::surface::{Clip, Window};
use crate::upload::flow::Owner;
use crate::upload::service::Client;
use crate::upload::{Credentials, Status, Upload};

pub use window::Library;
use window::{Done, Seen};

/// One card.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    Local(u64),
    /// Only on the server.
    Cloud(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Screenshot,
    Video,
    Gif,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Local,
    Both,
    Cloud,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: Key,
    /// Of the output here.
    pub output: u64,
    /// Epoch ms; the newest is first.
    pub at: u64,
    pub day: String,
    pub time: String,
    /// `at` in few letters.
    pub date: String,
    /// Epoch ms: the last edit, of what is only on the server its last upload.
    pub updated: u64,
    /// That day in few letters, today the time.
    pub updated_date: String,
    pub kind: Kind,
    /// Of what is shown.
    pub bytes: u64,
    /// More of it here, to undo edits.
    pub undo: u64,
    /// `None`: only on the server.
    pub item: Option<Item>,
    /// The live link of what is shown, and its last day.
    pub link: Option<(Upload, String)>,
    /// Live links of earlier versions.
    pub older: Vec<Upload>,
    /// It had a link that is past its date.
    pub ended: bool,
    /// It has links, also ended ones and those of other accounts.
    pub linked: bool,
    pub kept: bool,
    /// The server had the same when the list was read, for longer than a week. It is asked again
    /// before anything is erased.
    pub safe: bool,
    /// The server has the same, however short.
    pub same: bool,
    /// When it goes to the Trash by itself, and that day.
    pub due: Option<(u64, String)>,
    /// When its link ends, by the clock of this computer.
    pub ends: Option<u64>,
}

impl Entry {
    pub fn place(&self) -> Place {
        match (&self.key, &self.link) {
            (Key::Cloud(_), _) => Place::Cloud,
            (_, Some(_)) => Place::Both,
            (_, None) => Place::Local,
        }
    }

    pub fn is_here(&self) -> bool {
        self.place() != Place::Cloud
    }

    pub fn revision(&self) -> Option<Revision> {
        match self.key {
            Key::Local(item) => Some(Revision {
                item,
                output: self.output,
            }),
            Key::Cloud(_) => None,
        }
    }

    pub fn links(&self) -> impl Iterator<Item = &Upload> {
        let current = self.link.iter().map(|(link, _)| link);
        current.chain(&self.older)
    }
}

fn kind_of(extension: Option<&str>) -> Kind {
    match extension {
        Some("mp4") => Kind::Video,
        Some("gif") => Kind::Gif,
        _ => Kind::Screenshot,
    }
}

/// `Today`, `Yesterday`, else the day, with its year only when it is another one.
fn day_names(now: u64, date: impl Fn(u64) -> String) -> impl Fn(String) -> String {
    let today = date(now);
    // By hours: a day with a change of the clock has not 24 of them.
    let mut before = (1..=25).map(|hours| date(now.saturating_sub(hours * 60 * 60 * 1000)));
    let yesterday = before.find(|day| *day != today);
    move |day| match today.rfind(", ") {
        _ if day == today => "Today".into(),
        _ if Some(&day) == yesterday.as_ref() => "Yesterday".into(),
        Some(year) => day.strip_suffix(&today[year..]).unwrap_or(&day).into(),
        None => day,
    }
}

/// `date`: the day, ending in `, <year>`, and the time. `short`: a day in few letters.
pub fn entries(
    history: &History,
    list: &List,
    now: u64,
    date: impl Fn(u64) -> (String, String),
    short: impl Fn(u64) -> String,
) -> Vec<Entry> {
    let name = day_names(now, |at| date(at).0);
    let date = |at| {
        let (day, time) = date(at);
        (name(day), time)
    };
    let recent = |at| match date(at) {
        (day, time) if day == "Today" => time,
        _ => short(at),
    };
    let mut known = HashSet::new();
    let (rows, online) = (list.by_id(), list.time(now));
    let ends = |at: u64| Some(at.saturating_sub(online).saturating_add(now));
    let mut entries: Vec<_> = history
        .items()
        .iter()
        .map(|item| {
            let own = || item.meta.uploads.iter().filter(|link| list.owns(link));
            known.extend(own().map(|link| link.public_id.as_str()));
            let is_live = |link: &&Upload| link.expires_at > online;
            let is_current = |link: &&Upload| link.output_rev == item.meta.rev;
            let link = own().rev().filter(is_live).find(is_current);
            let (bytes, undo) = item.bytes();
            let (at, updated) = (item.meta.captured(), item.updated());
            let (day, time) = date(at);
            let listed =
                |link: &Upload| list.owns(link) && rows.contains_key(link.public_id.as_str());
            Entry {
                safe: item.online(online + SAFE_MS).any(listed),
                same: item.online(online).any(listed),
                key: Key::Local(item.meta.created_at),
                output: item.meta.rev,
                at,
                day,
                time,
                date: short(at),
                updated,
                updated_date: recent(updated),
                kind: kind_of(item.file.extension().and_then(|kind| kind.to_str())),
                bytes,
                undo,
                item: Some(item.clone()),
                older: own()
                    .filter(is_live)
                    .filter(|one| link.is_none_or(|link| link.public_id != one.public_id))
                    .cloned()
                    .collect(),
                linked: !item.meta.uploads.is_empty(),
                ended: link.is_none() && own().any(|link| is_current(&link)),
                link: link.map(|link| (link.clone(), short(link.expires_at))),
                kept: item.meta.keep,
                due: history.due(item).map(|due| (due, short(due))),
                ends: link.and_then(|link| ends(link.expires_at)),
            }
        })
        .collect();
    let elsewhere = |row: &&Row| row.expires_at > online && !known.contains(row.public_id.as_str());
    entries.extend(list.rows.iter().filter(elsewhere).map(|row| {
        let (at, updated) = (row.captured(), row.updated());
        let (day, time) = date(at);
        Entry {
            key: Key::Cloud(row.public_id.clone()),
            output: 0,
            at,
            day,
            time,
            date: short(at),
            updated,
            updated_date: recent(updated),
            kind: kind_of(row.extension()),
            bytes: row.size_bytes,
            undo: 0,
            item: None,
            link: Some((list.link(row, 0), short(row.expires_at))),
            older: Vec::new(),
            ended: false,
            linked: false,
            kept: false,
            safe: false,
            same: false,
            due: None,
            ends: ends(row.expires_at),
        }
    }));
    entries.sort_by(|a, b| (b.at, &a.key).cmp(&(a.at, &b.key)));
    entries
}

pub fn items(history: &mut History, revisions: Vec<Revision>) -> io::Result<Vec<UploadItem>> {
    revisions
        .into_iter()
        .map(|revision| {
            history
                .item_of(revision)?
                .ok_or_else(|| io::Error::other("A capture changed. Try again."))
        })
        .collect()
}

pub fn duration(seconds: f64) -> Option<String> {
    (seconds.is_finite() && seconds > 0.0).then(|| {
        let seconds = (seconds.ceil() as u64).max(1);
        format!("{}:{:02}", seconds / 60, seconds % 60)
    })
}

/// As the Finder and the web say it.
pub fn size_text(bytes: u64) -> String {
    let bytes = bytes as f64;
    match bytes {
        ..1e3 => format!("{bytes} B"),
        ..999_500.0 => format!("{:.0} KB", bytes / 1e3),
        ..9_950_000.0 => format!("{:.1} MB", bytes / 1e6),
        ..999_500_000.0 => format!("{:.0} MB", bytes / 1e6),
        _ => format!("{:.2} GB", bytes / 1e9),
    }
}

/// `1.2 of 10 GB`.
pub fn space_text(space: Space) -> String {
    let used = size_text(space.used);
    let Some(limit) = space.limit else {
        return used;
    };
    let limit = match limit {
        1_000_000_000.. if limit % 1_000_000_000 == 0 => format!("{} GB", limit / 1_000_000_000),
        _ => size_text(limit),
    };
    let unit = |text: &str| text.rsplit(' ').next().map(str::to_owned);
    let same = unit(&used) == unit(&limit);
    let used = used.split(' ').next().filter(|_| same).unwrap_or(&used);
    format!("{used} of {limit}")
}

impl<S: Shell> Captures<S> {
    /// For the menu of the icon: the bytes here, then in the cloud as last heard, and the sentence
    /// of both. `None`: not counted yet. Nothing is read for it.
    pub fn glance(&self) -> Option<(Vec<String>, String)> {
        let local = size_text(local_bytes()?);
        let said = format!("{local} local");
        let list = self.list();
        Some(match list.read_at {
            0 => (vec![local], said),
            _ => {
                let said = format!("{said}, {} in Cloud", space_text(list.space));
                (vec![local, size_text(list.space.used)], said)
            }
        })
    }
}

#[derive(Default)]
pub struct Thumbnail {
    pub image: Option<Image>,
    pub duration: Option<String>,
}

/// The entry and its output.
pub type Picture = (Key, u64);

struct Request {
    size: PixelSize,
    /// `None`: of the server.
    pictures: Vec<(Picture, Option<Item>)>,
    folder: Option<PathBuf>,
    credentials: Option<Credentials>,
}

/// Decodes on a thread of its own until the sender is dropped. A new request ends the last one.
fn thumbnails<S: Shell>(
    shell: S,
    done: impl Fn(PixelSize, Picture, Thumbnail) + Send + 'static,
) -> Sender<Request> {
    let (send, receive) = mpsc::channel::<Request>();
    thread::spawn(move || {
        let mut client: Option<Client> = None;
        let mut folder: Option<PathBuf> = None;
        let mut size = PixelSize::default();
        let mut pictures = Vec::<(Picture, Option<Item>)>::new().into_iter();
        loop {
            let request = match receive.try_recv() {
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    if let Some((picture, item)) = pictures.next() {
                        let thumbnail = match (&item, &picture.0, &folder) {
                            (Some(item), ..) => local(&shell, item, size),
                            (None, Key::Cloud(id), Some(folder)) => {
                                small::<S>(folder, id, client.as_ref(), size)
                            }
                            _ => Thumbnail::default(),
                        };
                        done(size, picture, thumbnail);
                        continue;
                    }
                    receive.recv().ok()
                }
                newer => newer.ok(),
            };
            let Some(request) = request else { return };
            // The connection of the last one goes on for the same account.
            client = match (client, request.credentials) {
                (Some(client), Some(new)) if client.is_of(&new) => Some(client),
                (_, new) => new.map(Client::new),
            };
            (size, folder) = (request.size, request.folder);
            pictures = request.pictures.into_iter();
        }
    });
    send
}

/// From the original, as its render can be gone. Of a cut it has the first picture of the recording.
fn local<S: Shell>(shell: &S, item: &Item, size: PixelSize) -> Thumbnail {
    if item.meta.document != Document::default() {
        let image = small_of(shell, &item.file, &item.meta.document, size);
        return Thumbnail {
            image,
            duration: None,
        };
    }
    let mut thumbnail = S::thumbnail(&item.file, size);
    if let Some(Range { start, end }) = item.meta.trim {
        thumbnail.duration = duration((end - start) as f64 / SECOND as f64);
    }
    thumbnail
}

/// The small picture of the server, from the disk once it was here.
fn small<S: Shell>(folder: &Path, id: &str, client: Option<&Client>, size: PixelSize) -> Thumbnail {
    let file = folder.join(format!("{id}.jpg"));
    if !file.exists() {
        let got = client.and_then(|client| client.over(|client| client.thumb(id)).ok());
        let kept = got.map(|bytes| {
            fs::create_dir_all(folder)?;
            write_atomic(&file, &bytes)
        });
        if !matches!(kept, Some(Ok(()))) {
            return Thumbnail::default();
        }
    }
    S::thumbnail(&file, size)
}

#[derive(Default)]
struct Loss {
    /// Captures here with a link.
    linked: usize,
    /// All of these have one that is not past the date known here.
    live: bool,
    links: Links,
    edits: bool,
    upload: bool,
    trim: bool,
    /// Cards chosen that are only on the server.
    elsewhere: usize,
}

impl Loss {
    /// `count`: of captures here.
    fn asks(&self, count: usize) -> bool {
        let loses = self.linked > 0 || self.edits || self.upload || self.trim;
        count != 1 || self.elsewhere > 0 || loses
    }
}

#[derive(Default)]
struct Links {
    /// Whose links can be deleted from here; `None`: there are none.
    ours: Option<String>,
    others: bool,
}

/// `None`: there is nothing to ask, and `asks` does not want it anyway. `count`: of captures here.
fn deletion(platform: Platform, count: usize, loss: &Loss, asks: bool) -> Option<Question> {
    let more = loss.elsewhere;
    if count == 0 {
        return Some(Question {
            title: match more {
                1 => "Delete this file from Cloud?".into(),
                _ => format!("Delete {more} files from Cloud?"),
            },
            details: match more {
                1 => "It is only in Cloud. The file and its link are deleted permanently.".into(),
                _ => "They are only in Cloud. The files and their links are deleted permanently."
                    .into(),
            },
            act: "Delete from Cloud",
            more: None,
            leave: "Cancel",
            careful: true,
        });
    }
    if !asks && !loss.asks(count) {
        return None;
    }
    let bin = platform.bin();
    let mut details = if count == 1 {
        format!("The local copy moves to the {bin}. Files saved elsewhere stay.")
    } else {
        format!("Local copies move to the {bin}. Files saved elsewhere stay.")
    };
    for (told, sentence) in [
        (loss.upload, " Uploads in progress will be canceled."),
        (loss.trim, " A trim in progress will be discarded."),
    ] {
        if told {
            details.push_str(sentence);
        }
    }
    let ours = loss.links.ours.is_some() || more > 0;
    let act = if ours {
        if count == 1 {
            "Delete Local Copy"
        } else {
            "Delete Local Copies"
        }
    } else {
        "Delete"
    };
    if ours {
        let one = loss.linked + more == 1 && !loss.links.others;
        let keep = match (loss.live || loss.linked == 0, one) {
            (true, true) => "the link stays active",
            (true, false) => "the links stay active",
            (false, true) => "the link stays as it is",
            (false, false) => "the links stay as they are",
        };
        let stop = match (&loss.links.ours, loss.links.others, one) {
            (Some(ours), true, _) => format!("links for {ours} are deleted permanently"),
            (_, _, true) => "the link is deleted permanently".into(),
            _ => "the links are deleted permanently".into(),
        };
        details.push_str(&format!(
            "\n\n{act}: {keep}.\nDelete Local and Cloud: {stop}."
        ));
        if more > 0 {
            let some = if more == 1 {
                "1 capture is only in Cloud.".into()
            } else {
                format!("{more} captures are only in Cloud.")
            };
            details.push(' ');
            details.push_str(&some);
        }
        if loss.links.others {
            details.push(' ');
            details.push_str(OTHERS_STAY);
        }
    } else if loss.links.others {
        details.push_str("\n\n");
        details.push_str(NOT_OURS);
    }
    Some(Question {
        title: if count + more == 1 {
            "Delete this capture?".into()
        } else {
            format!("Delete {} captures?", count + more)
        },
        details,
        act,
        more: ours.then_some("Delete Local and Cloud"),
        leave: "Cancel",
        careful: true,
    })
}

const NOT_OURS: &str = "Links from an account that is not signed in stay.";
const OTHERS_STAY: &str = "Links from another account or server stay.";
const NOT_COPIED: &str = "Could not copy the selection.";

/// What the window can say of the server.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Cloud {
    /// No account.
    #[default]
    Off,
    /// For the first time.
    Reading,
    Ready,
    /// No answer; what is shown is from this long ago.
    Away(Option<String>),
}

fn ago(ms: u64) -> String {
    let minutes = ms / 60_000;
    match minutes {
        0..60 => format!("{} min ago", minutes.max(1)),
        60..1440 => format!("{} h ago", minutes / 60),
        _ => format!("{} d ago", minutes / 1440),
    }
}

impl<S: Shell> Captures<S> {
    pub fn open_library(&self) {
        self.open_library_at(None);
    }

    pub(crate) fn open_library_at(&self, id: Option<u64>) {
        self.shell.cancel();
        if let Some(library) = self.library() {
            library.show();
            if let Some(id) = id {
                library.update(|library| library.locate(id));
            }
            return;
        }
        let system = self.shell.clone();
        let requests = thumbnails(self.shell.clone(), move |size, picture, thumbnail| {
            system.post(move || {
                S::with(|captures| {
                    if let Some(library) = captures.library() {
                        library.update(|library| library.thumbnail(size, picture, thumbnail));
                    }
                });
            });
        });
        let library = self.shell.open_library(
            move |command| {
                S::with(|captures| match command {
                    Command::Thumbnails(size, pictures) => {
                        let _ = requests.send(Request {
                            size,
                            pictures,
                            folder: captures.sync.borrow().folder.clone(),
                            credentials: captures.uploads.borrow().credentials(),
                        });
                    }
                    command => captures.library_command(command),
                });
            },
            || {
                S::with(|captures| {
                    captures.library.take();
                    captures.look_away();
                });
            },
        );
        self.library.replace(library.clone());
        if let Some((library, id)) = library.zip(id) {
            library.update(|library| library.locate(id));
        }
        self.show_open();
        self.look_at_folder(true);
        self.show_cloud();
        self.look_at_cloud();
    }

    pub fn library(&self) -> Option<S::Host<Library>> {
        self.library.borrow().clone()
    }

    pub(crate) fn refresh_library(&self) {
        if self.library().is_none() {
            return;
        }
        let list = self.list();
        self.day.replace(S::day(now()));
        self.look_up(
            move |history| Ok(S::entries(history, &list)),
            |captures, entries| match (captures.library(), entries) {
                (Some(library), Ok(entries)) => library.update(|library| library.replace(entries)),
                (Some(_), Err(error)) => captures
                    .shell
                    .fail("Could not load the Library.", error.to_string()),
                (None, _) => {}
            },
        );
    }

    /// `stale`: what the Library shows is known to be past.
    fn look_at_folder(&self, stale: bool) {
        if stale || *self.day.borrow() != S::day(now()) {
            self.refresh_library();
        }
    }

    pub(crate) fn tell_library(&self, done: Done) {
        if let Some(library) = self.library() {
            library.update(|library| library.done(done));
        }
    }

    pub(crate) fn show_open(&self) {
        if let Some(library) = self.library() {
            let open = self.editors.items().into_iter();
            let open = open.chain(self.trimmers.items()).collect();
            library.update(|library| library.opened(open));
        }
    }

    /// Whether the server answers, and what is under way.
    pub(crate) fn show_cloud(&self) {
        let Some(library) = self.library() else {
            return;
        };
        let mut tracks: HashMap<_, _> = {
            let uploads = self.uploads.borrow();
            let up = uploads.tracks.borrow();
            let up = up.iter();
            up.map(|(id, track)| (Key::Local(*id), *track)).collect()
        };
        let connected = self.uploads.borrow().owner().is_some();
        let away = {
            let sync = self.sync.borrow();
            let down = sync.tracks();
            tracks.extend(down.map(|(id, track)| (Key::Cloud(id.clone()), track)));
            sync.away
        };
        let list = self.list();
        let read_at = list.read_at;
        let cloud = match () {
            () if !connected => Cloud::Off,
            () if away => {
                let since = (read_at > 0).then(|| ago(now().saturating_sub(read_at)));
                Cloud::Away(since)
            }
            () if read_at == 0 => Cloud::Reading,
            () => Cloud::Ready,
        };
        library.update(|library| library.tell(cloud, list.space, tracks));
    }

    pub(crate) fn look_up<T: Send + 'static>(
        &self,
        apply: impl FnOnce(&mut History) -> io::Result<T> + Send + 'static,
        done: impl FnOnce(&Self, io::Result<T>) + Send + 'static,
    ) {
        let system = self.shell.clone();
        self.send(Order::Library(Box::new(move |history| {
            let result = history
                .as_mut()
                .map_err(|error| io::Error::other(error.to_string()))
                .and_then(apply);
            if let Ok(history) = history {
                weigh(history, None);
            }
            system.post(move || S::with(|captures| done(captures, result)));
        })));
    }

    fn library_command(&self, command: Command) {
        match command {
            Command::Focused { stale } => {
                self.look_at_folder(stale);
                self.look_at_cloud();
            }
            Command::Retry => self.read_cloud(),
            Command::Connect => self.connect_library(),
            Command::Settings => self.shell.show_general(),
            Command::CleanUp(what) => {
                self.shell
                    .present(move |captures| captures.ask_to_clean(what));
            }
            Command::Open(id) => self.open_editor(Some(id)),
            Command::Browse(url) => self.open_link(&url),
            Command::Look(id, size) => self.look(id, size),
            Command::LookAway => self.look_away(),
            Command::Upload(revisions) => self.upload_all(revisions),
            Command::Download(ids) => self.download(&ids),
            Command::Cancel(keys) => {
                for key in keys {
                    match key {
                        Key::Local(id) => {
                            let cancelled = self.uploads.borrow_mut().edited(id);
                            if let Some(place) = self.place(id).filter(|_| cancelled) {
                                place.tell(Status::Failed("Upload canceled"));
                            }
                        }
                        Key::Cloud(id) => self.stop_download(&id),
                    }
                }
                self.report();
            }
            Command::CopyLinks(links) => {
                let (change, count) = (self.shell.change(), links.len());
                let ids = links
                    .iter()
                    .map(|(revision, _)| Some(revision.as_ref()?.item));
                let ids: Option<Vec<_>> = ids.collect();
                self.current_links(links, move |captures, links| {
                    if links.len() < count {
                        let why = "Close its window first.".into();
                        return captures.shell.fail("A capture changed.", why);
                    }
                    match captures.shell.replace(change, urls(&links)) {
                        Ok(change) => {
                            // A file only on the server is no capture here: that copy stays.
                            if let Some(ids) = ids {
                                captures.put(ids, change);
                            }
                            captures.compare_links();
                        }
                        Err(why) => captures.shell.fail("Could not copy the link.", why),
                    }
                });
            }
            Command::Copy(revisions) => self.copy_items(revisions),
            Command::Save(revisions) => {
                self.hand_out("Could not save copies.", revisions, |captures, items| {
                    let file = |one: UploadItem| (Revision::from(&one.item), one.file, one.hold);
                    captures.save(items.into_iter().map(file).collect(), Asker::Library);
                });
            }
            Command::Drag(gesture, revisions) => {
                let what = "Could not prepare the selection.";
                self.hand_out(what, revisions, move |captures, items| {
                    if let Some(library) = captures.library() {
                        library.update(|library| library.drag_files(gesture, items));
                    }
                });
            }
            Command::Show(ids) => self.show_files(ids),
            Command::Keep(ids, keep) => self.look_up(
                move |history| history.keep(&ids, keep),
                |captures, kept| {
                    if let Err(error) = kept {
                        let what = "Could not change the protection from cleanup.";
                        captures.shell.fail(what, error.to_string());
                    }
                    captures.refresh_library();
                },
            ),
            Command::Delete(ids, rows) => self.ask_about(ids, rows),
            Command::DeleteLinks { links, older, stay } => {
                self.shell
                    .present(move |captures| captures.ask_to_delete_links(links, older, stay));
            }
            Command::Thumbnails(..) => unreachable!("sent to the thread"),
        }
    }

    fn look_away(&self) {
        self.look.take().store(true, Ordering::Relaxed);
    }

    /// First what is here of it, then the picture itself. Of a video its first one is enough, and
    /// the file is read only when the server has none.
    fn look(&self, id: String, size: PixelSize) {
        let list = self.list();
        let row = list.rows.iter().find(|row| row.public_id == id).cloned();
        let Some((row, folder)) = row.zip(self.sync.borrow().folder.clone()) else {
            return;
        };
        let client = self.uploads.borrow().credentials().map(Client::new);
        let system = self.shell.clone();
        self.look_away();
        let stop = self.look.borrow().clone();
        thread::spawn(move || {
            let show = |image: Option<Image>, seen| {
                let (id, stop) = (row.public_id.clone(), stop.clone());
                system.post(move || {
                    S::with(|captures| {
                        let open = !stop.load(Ordering::Relaxed);
                        if let Some(library) = captures.library().filter(|_| open) {
                            library.update(|library| library.looked(&id, image, seen));
                        }
                    });
                });
            };
            let video = row.extension() == Some("mp4");
            let first = small::<S>(&folder, &row.public_id, client.as_ref(), size).image;
            let done = video && first.is_some();
            show(first, if done { Seen::Whole } else { Seen::Loading });
            let (Some(client), Some(kind)) = (client.filter(|_| !done), row.extension()) else {
                return;
            };
            if stop.load(Ordering::Relaxed) {
                return;
            }
            // Opened again, it is read again while the first reading still ends.
            let file = folder.join(format!("{}-{}-look.{kind}", row.public_id, now()));
            let got = fetch(&client, &row, &file, &stop, |_| {});
            if stop.load(Ordering::Relaxed) {
                let _ = fs::remove_file(file);
                return;
            }
            if got.is_err() {
                // Is the server still there?
                system.post(|| {
                    S::with(|captures| captures.read_cloud());
                });
            }
            let image = got.ok().and_then(|()| S::thumbnail(&file, size).image);
            let _ = fs::remove_file(file);
            if let Some(jpeg) = image.as_ref().filter(|_| video).and_then(S::jpeg) {
                let _ = write_atomic(&folder.join(format!("{}.jpg", row.public_id)), &jpeg);
            }
            let seen = match &image {
                Some(_) => Seen::Whole,
                None => Seen::Failed,
            };
            show(image, seen);
        });
    }

    /// The files of all of `revisions`, each as its window shows it, or `what` is told.
    fn hand_out(
        &self,
        what: &'static str,
        revisions: Vec<Revision>,
        done: impl FnOnce(&Self, Vec<UploadItem>) + Send + 'static,
    ) {
        self.look_up(
            move |history| {
                let cuts = history.unmade(&revisions);
                if cuts.is_empty() {
                    return items(history, revisions).map(Ok);
                }
                Ok(Err(cuts))
            },
            move |captures, found| match found {
                Ok(Err(cuts)) => captures.make_again(cuts),
                Ok(Ok(items)) if items.iter().all(|one| captures.shows(&one.item)) => {
                    done(captures, items);
                }
                Ok(_) => captures
                    .shell
                    .fail("A capture changed.", "Close its window first.".into()),
                Err(error) => captures.shell.fail(what, error.to_string()),
            },
        );
    }

    /// Exports `cuts`, for the next time they are asked for. One in a window is under way already.
    pub(crate) fn make_again(&self, cuts: Vec<(Item, Hold)>) {
        if cuts.is_empty() {
            return;
        }
        if let Some(library) = self.library() {
            library.update(|library| library.say("Preparing…".into()));
        }
        for (item, hold) in cuts {
            let (id, range) = (item.meta.created_at, item.meta.trim);
            let idle = self.trimmers.get(id).is_none() && self.preparing.borrow_mut().insert(id);
            let Some(cut) = range.filter(|_| idle) else {
                continue;
            };
            let (system, writer) = (self.shell.clone(), self.writer.clone());
            self.exports.run(move || {
                let made = system.open_recording(item, hold);
                let made = made.and_then(|one| trim::export::<S>(&one, cut, &Stop::default()));
                let _ = writer.send(Order::Library(Box::new(move |history| {
                    let made = made.and_then(|export| match history {
                        Ok(history) => history.remake(id, range, &export.0),
                        Err(error) => Err(io::Error::other(error.to_string())),
                    });
                    system.post(move || S::with(|captures| captures.made_again(id, made)));
                })));
            });
        }
    }

    fn made_again(&self, id: u64, made: io::Result<()>) {
        self.preparing.borrow_mut().remove(&id);
        if let Err(error) = made {
            let what = "Could not prepare the recording.";
            return self.shell.fail(what, error.to_string());
        }
        if let Some(library) = self.library() {
            library.update(|library| library.say("Ready".into()));
        }
    }

    /// One picture as an image, everything else as files.
    fn copy_items(&self, revisions: Vec<Revision>) {
        let Some(change) = self.shell.clear(self.shell.change()) else {
            return self
                .shell
                .fail(NOT_COPIED, "Another application uses the clipboard.".into());
        };
        self.compare_links();
        let ids: Vec<_> = revisions.iter().map(|revision| revision.item).collect();
        let copied = Change::default();
        self.put_later(ids.clone(), change, copied.clone());
        self.hand_out(NOT_COPIED, revisions, move |captures, items| {
            let is_png = |one: &UploadItem| {
                let kind = one.file.extension();
                kind.is_some_and(|kind| kind == "png")
            };
            if items.len() == 1 && is_png(&items[0]) {
                let shell = captures.shell.clone();
                let claim = shell.claim_at(change);
                let copy = move |_: &mut History| {
                    let png = fs::read(&items[0].file)?;
                    let (image, scale) = shell.decode(&png)?;
                    shell
                        .copy(claim, &image, scale, Arc::new(png), copied)
                        .ok_or_else(|| io::ErrorKind::InvalidData.into())
                };
                return captures.look_up(copy, |captures, copied: io::Result<()>| {
                    if let Err(error) = copied {
                        captures.shell.fail(NOT_COPIED, error.to_string());
                    }
                });
            }
            let files = items.iter().map(|one| one.file.clone()).collect();
            match captures.shell.replace(change, Clip::Files(files)) {
                Ok(change) => captures.put(ids, change),
                Err(why) => captures.shell.fail(NOT_COPIED, why),
            }
        });
    }

    /// `rows`: of files only on the server.
    fn ask_about(&self, ids: Vec<u64>, rows: Vec<Upload>) {
        self.look_up(
            move |history| {
                let chosen = |item: &&Item| ids.contains(&item.meta.created_at);
                Ok(history.items().iter().filter(chosen).cloned().collect())
            },
            move |captures, items: io::Result<Vec<Item>>| {
                captures.shell.present(move |captures| match items {
                    _ if captures.library().is_none() => {}
                    Ok(items) if items.is_empty() && rows.is_empty() => captures.refresh_library(),
                    Ok(items) => {
                        let owner = captures.uploads.borrow().owner();
                        captures.delete(&items, rows, By::Library, owner);
                    }
                    Err(error) => captures
                        .shell
                        .fail("Could not delete the selection.", error.to_string()),
                });
            },
        );
    }

    fn links(items: &[Item], owner: Option<&Owner>) -> Links {
        let owns = |link: &Upload| owner.is_some_and(|owner| owner.owns(link));
        let all = || items.iter().flat_map(|item| &item.meta.uploads);
        Links {
            ours: all().any(owns).then(|| owner.unwrap().name()),
            others: all().any(|link| !owns(link)),
        }
    }

    fn ask_to_clean(&self, what: CleanUp) {
        let CleanUp {
            safe,
            only,
            ending,
            frees,
        } = what;
        let count = safe.len() + only.len();
        let bin = S::PLATFORM.bin();
        let mut details = Vec::new();
        if !safe.is_empty() {
            let freed = size_text(frees[0]);
            details.push(match safe.len() {
                1 => format!(
                    "1 is in Cloud: its local copy is erased permanently ({freed} freed) if Cloud \
                     confirms the same file, else moved to the {bin}. Its link stays active."
                ),
                count => format!(
                    "{count} are in Cloud: their local copies are erased permanently ({freed} \
                     freed) if Cloud confirms the same files, else moved to the {bin}. Their \
                     links stay active."
                ),
            });
        }
        if !only.is_empty() {
            let are = |count| if count == 1 { "is" } else { "are" };
            let local = only.len() - ending;
            let ending = (ending > 0)
                .then(|| format!("{ending} {} in Cloud for 7 days or less", are(ending)));
            let local =
                (local > 0).then(|| format!("{local} {} not in Cloud or edited since", are(local)));
            let what: Vec<_> = ending.into_iter().chain(local).collect();
            details.push(format!(
                "{}: moved to the {bin} ({} freed when it is emptied).",
                what.join(", "),
                size_text(frees[1])
            ));
        }
        details.push("Files saved elsewhere stay.".into());
        let asked = self.shell.ask(&Question {
            title: match count {
                1 => "Remove this local copy?".into(),
                count => format!("Remove {count} local copies?"),
            },
            details: details.join("\n\n"),
            act: if count == 1 {
                "Remove Local Copy"
            } else {
                "Remove Local Copies"
            },
            more: None,
            leave: "Cancel",
            careful: true,
        });
        if asked {
            self.clean(safe, only);
        }
    }

    pub(crate) fn cleaned(&self, freed: io::Result<Freed>) {
        self.refresh_library();
        let said = match freed {
            Ok(Freed {
                erased,
                trashed,
                left,
            }) => {
                let bin = S::PLATFORM.bin();
                let erased = (erased > 0).then(|| format!("{} freed", size_text(erased)));
                let trashed = (trashed > 0).then(|| format!("{trashed} moved to {bin}"));
                let left = (left > 0).then(|| format!("{left} not removed"));
                let all: Vec<_> = [erased, trashed, left].into_iter().flatten().collect();
                all.join(" · ")
            }
            Err(error) => {
                return self.shell.fail("Nothing was removed.", error.to_string());
            }
        };
        if let Some(library) = self.library() {
            library.update(|library| library.say(said));
        }
    }

    /// `older`: only those of earlier versions. `stay`: current ones of the same captures.
    fn ask_to_delete_links(&self, links: Vec<Upload>, older: bool, stay: usize) {
        let one = links.len() == 1;
        let title = match (older, one) {
            (true, true) => "Delete this older link?".into(),
            (true, false) => format!("Delete {} older links?", links.len()),
            (false, true) => "Delete this link?".into(),
            (false, false) => format!("Delete {} links?", links.len()),
        };
        let mut details = String::from(if one {
            "The link stops working permanently."
        } else {
            "The links stop working permanently."
        });
        details.push_str(match stay {
            0 => " Local copies stay.",
            1 => " The current link stays.",
            _ => " The current links stay.",
        });
        let asked = self.shell.ask(&Question {
            title,
            details,
            act: if one { "Delete Link" } else { "Delete Links" },
            more: None,
            leave: "Cancel",
            careful: true,
        });
        if asked {
            self.order_deletion(links);
        }
    }

    /// By its own window. `silently`: with its files on the server, and no question.
    pub(crate) fn delete_here(&self, id: u64, silently: bool) {
        let at_press = self.uploads.borrow().owner();
        let deleting = silently.then(|| self.uploads.borrow().deleting());
        self.look_up(
            move |history| {
                let mut items = history.items().iter();
                let item = items.find(|item| item.meta.created_at == id);
                Ok(item.cloned())
            },
            move |captures, item: io::Result<Option<Item>>| {
                captures.shell.present(move |captures| {
                    let _deleting = deleting;
                    let Ok(Some(item)) = item else {
                        return captures.not_deleted(id);
                    };
                    let (by, owner) = if silently {
                        (By::First, at_press)
                    } else {
                        (By::Window, captures.uploads.borrow().owner())
                    };
                    captures.delete(&[item], Vec::new(), by, owner);
                });
            },
        );
    }

    fn not_deleted(&self, id: u64) {
        if let Some(place) = self.place(id) {
            place.bring_back();
            place.keep(Some("Could not delete"));
        }
    }

    /// `owner`: whose links go, also when another one connects under the question.
    fn delete(&self, items: &[Item], rows: Vec<Upload>, by: By, owner: Option<Owner>) {
        let ids: Vec<_> = items.iter().map(|item| item.meta.created_at).collect();
        let now = self.list().time(now());
        let live = |link: &Upload| link.expires_at > now;
        let linked = items.iter().filter(|item| !item.meta.uploads.is_empty());
        let loss = Loss {
            linked: linked.clone().count(),
            live: linked
                .clone()
                .all(|item| item.meta.uploads.iter().any(live)),
            links: Self::links(items, owner.as_ref()),
            edits: items.iter().any(|item| !self.shows(item)),
            upload: ids.iter().any(|id| self.uploads.borrow().uploading(*id)),
            trim: ids
                .iter()
                .any(|id| self.of_trim(*id, Trim::gives_out) == Some(true)),
            elsewhere: rows.len(),
        };
        let answer = if ids.iter().any(|id| self.is_exporting(*id)) {
            let why = "A copy is still being saved.".into();
            self.shell.fail("Nothing was deleted.", why);
            Answer::Leave
        } else if by == By::First {
            Answer::More
        } else {
            let question = deletion(S::PLATFORM, ids.len(), &loss, by == By::Window);
            question.map_or(Answer::Act, |question| self.shell.choose(&question))
        };
        if answer == Answer::Leave {
            for place in ids.iter().filter_map(|&id| self.place(id)) {
                place.keep(None);
            }
            return;
        }
        // Its window means the capture everywhere: a link can have come under the question.
        let everywhere = by != By::Library && loss.links.ours.is_none();
        let everywhere = everywhere || answer == Answer::More;
        if ids.is_empty() {
            return self.order_deletion(rows);
        }
        self.take_back(&ids);
        let owner = owner.filter(|_| everywhere);
        let rows = if everywhere { rows } else { Vec::new() };
        let mut exports = ids.clone();
        exports.retain(|id| self.of_trim(*id, Trim::stop_export) == Some(true));
        for &id in &ids {
            self.uploads.borrow_mut().discard(id, everywhere);
            match self.place(id) {
                Some(place) if by == By::Library => place.close(),
                // It comes back when the Trash refuses.
                Some(place) => self.shell.step_aside(&place),
                None => {}
            }
        }
        // The question has told it.
        let told = (by == By::First && loss.links.others).then_some(match loss.links.ours {
            Some(_) => OTHERS_STAY,
            None => NOT_OURS,
        });
        let own = ids.first().copied().filter(|_| by != By::Library);
        let asked = ids.clone();
        let deleting = owner.is_some().then(|| self.uploads.borrow().deleting());
        let done = move |deleted: io::Result<()>, mut links: Vec<Upload>| {
            let _deleting = deleting;
            S::with(|captures| {
                // What was on its way at the press has landed by now.
                captures.take_back(&asked);
                captures.refresh_library();
                links.extend(rows);
                captures.order_deletion(links);
                if deleted.is_err() {
                    captures.uploads_stay(asked);
                }
                if let Some(id) = own {
                    if deleted.is_err() {
                        return captures.not_deleted(id);
                    }
                    if let Some(place) = captures.place(id) {
                        place.close();
                    }
                    if let Some(told) = told {
                        captures.shell.fail("A link still works.", told.into());
                    }
                    return;
                }
                if let Err(error) = deleted {
                    captures
                        .shell
                        .fail("Some captures could not be deleted.", error.to_string());
                }
            });
        };
        let mine = owner.map(|owner| Box::new(move |link: &Upload| owner.owns(link)) as Mine);
        let order = Order::Delete(ids, mine, Box::new(done));
        if exports.is_empty() {
            return self.send(order);
        }
        self.deletions.borrow_mut().push((exports, order));
    }
}

/// Where a deletion was asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    Library,
    /// The window of the capture.
    Window,
    /// The one that opened by itself, when the capture was made.
    First,
}

/// Captures to go from this computer.
pub(crate) fn urls(links: &[Upload]) -> Clip {
    let urls: Vec<_> = links.iter().map(|link| link.url.as_str()).collect();
    Clip::Text(urls.join("\n"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct CleanUp {
    /// In the cloud too.
    pub safe: Vec<Revision>,
    pub only: Vec<Revision>,
    /// How many of `only` the server has too, but not for long.
    pub ending: usize,
    /// Bytes: of `safe`, of `only`.
    pub frees: [u64; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// The window has the keyboard. `stale`: a link in it has ended since.
    Focused {
        stale: bool,
    },
    /// Of the reading of the list.
    Retry,
    Connect,
    /// Where the time is that captures stay.
    Settings,
    CleanUp(CleanUp),
    Open(u64),
    Browse(String),
    Look(String, PixelSize),
    LookAway,
    Copy(Vec<Revision>),
    Save(Vec<Revision>),
    /// The revision: of a capture here.
    CopyLinks(Vec<(Option<Revision>, Upload)>),
    Upload(Vec<Revision>),
    Download(Vec<String>),
    /// What is under way.
    Cancel(Vec<Key>),
    Drag(u64, Vec<Revision>),
    Show(Vec<u64>),
    /// Whether their time never ends.
    Keep(Vec<u64>, bool),
    /// Captures here, and files only on the server.
    Delete(Vec<u64>, Vec<Upload>),
    DeleteLinks {
        links: Vec<Upload>,
        older: bool,
        stay: usize,
    },
    Thumbnails(PixelSize, Vec<(Picture, Option<Item>)>),
}

#[cfg(test)]
mod tests;
