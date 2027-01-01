//! What is read from the server by itself, the list, and what is asked for: downloads.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use super::{List, Row, fetch};
use crate::captures::{Captures, Shell};
use crate::geometry::PixelSize;
use crate::history::{Revision, now, png_size};
use crate::library::window::Done;
use crate::upload::service::{Client, Code};
use crate::upload::{Failure, Live, Track};

/// The window can get the keyboard many times in a minute.
const OFTEN_MS: u64 = 30_000;

#[derive(Default)]
pub(crate) struct Sync {
    /// Of `List` and of the small pictures. `None`: nothing is kept.
    pub folder: Option<PathBuf>,
    list: Arc<List>,
    reading: bool,
    /// Readings begun; the last one whose answer is shown.
    asked: u64,
    shown: u64,
    /// Something changed while it was read.
    again: bool,
    /// The server did not answer the last time.
    pub away: bool,
    downloads: BTreeMap<String, Download>,
}

struct Download {
    stop: Arc<AtomicBool>,
    track: Track,
}

impl Sync {
    pub fn new(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            ..Self::default()
        }
    }

    pub fn tracks(&self) -> impl Iterator<Item = (&String, Track)> {
        let all = self.downloads.iter();
        all.map(|(id, download)| (id, download.track))
    }
}

type Answer = Result<List, Failure>;

impl<S: Shell> Captures<S> {
    /// What the last start left.
    pub(crate) fn load_cloud(&self) {
        let Some(folder) = self.sync.borrow().folder.clone() else {
            return;
        };
        self.look_up(
            move |_| {
                // Left by a killed process.
                sweep(&folder, |name| {
                    name.contains("-new.") || name.contains("-look.")
                });
                Ok(List::load(&folder))
            },
            |captures, list| {
                let mut sync = captures.sync.borrow_mut();
                let Some(list) = list.ok().filter(|_| sync.list.read_at == 0) else {
                    return;
                };
                sync.list = Arc::new(list);
                drop(sync);
                captures.leave_cloud();
                captures.refresh_library();
                captures.show_cloud();
            },
        );
    }

    /// Of the account in use, without rows until the server answered.
    pub(crate) fn list(&self) -> Arc<List> {
        let Some(owner) = self.uploads.borrow().owner() else {
            return Arc::default();
        };
        let list = self.sync.borrow().list.clone();
        if list.account == owner.account && list.server == owner.server {
            return list;
        }
        Arc::new(List {
            account: owner.account,
            server: owner.server,
            ..List::default()
        })
    }

    pub(crate) fn look_at_cloud(&self) {
        let read_at = self.list().read_at;
        let (reading, away) = {
            let sync = self.sync.borrow();
            (sync.reading, sync.away)
        };
        if !reading && (away || now().abs_diff(read_at) > OFTEN_MS) {
            self.read_cloud();
        }
    }

    pub(crate) fn read_cloud(&self) {
        if self.library().is_none() {
            return;
        }
        let Some(client) = self.uploads.borrow().client() else {
            return;
        };
        let mut sync = self.sync.borrow_mut();
        if sync.reading {
            sync.again = true;
            return;
        }
        sync.reading = true;
        drop(sync);
        self.ask(client, |captures, turn, live, known, list| {
            captures.cloud_read(turn, live, known, list);
        });
    }

    fn ask(
        &self,
        client: Client,
        done: impl FnOnce(&Self, u64, &Live, HashSet<String>, Answer) + Send + 'static,
    ) {
        let turn = {
            let mut sync = self.sync.borrow_mut();
            sync.asked += 1;
            sync.asked
        };
        let mut known = self.listed();
        self.look_up(
            |history| Ok(history.public_ids()),
            move |captures, own| {
                let system = captures.shell.clone();
                known.extend(own.unwrap_or_default());
                thread::spawn(move || {
                    let list = List::read(&client);
                    system.post(move || {
                        S::with(|captures| done(captures, turn, &client.live, known, list));
                    });
                });
            },
        );
    }

    /// A download can end while the next list is read: its link was known before too.
    pub(crate) fn listed(&self) -> HashSet<String> {
        let list = self.list();
        list.rows.iter().map(|row| row.public_id.clone()).collect()
    }

    /// `live`: of the sign-in it was read with. `known`: the links there were before.
    pub(crate) fn cloud_read(&self, turn: u64, live: &Live, known: HashSet<String>, list: Answer) {
        let mut sync = self.sync.borrow_mut();
        sync.reading = false;
        let again = std::mem::take(&mut sync.again);
        drop(sync);
        self.take(turn, live, known, list);
        if again {
            self.read_cloud();
        }
    }

    /// `None`: no list, a later one is known, or the sign-in has ended.
    fn take(
        &self,
        turn: u64,
        live: &Live,
        known: HashSet<String>,
        list: Answer,
    ) -> Option<Arc<List>> {
        let ours = live.load(Ordering::Relaxed);
        let mut sync = self.sync.borrow_mut();
        let newest = turn >= sync.shown;
        if newest {
            sync.shown = turn;
            // An answer to the account before says nothing about this one.
            sync.away = list.is_err() && ours;
        }
        drop(sync);
        let list = match list {
            Ok(list) if ours && newest => Some(Arc::new(list)),
            Err(Failure::SignInRequired) => {
                self.refused(live);
                None
            }
            _ => None,
        };
        if let Some(list) = list.clone() {
            self.show_list(list, known);
        }
        self.show_cloud();
        list
    }

    fn show_list(&self, list: Arc<List>, known: HashSet<String>) {
        let folder = self.sync.borrow().folder.clone();
        self.sync.borrow_mut().list = list.clone();
        self.look_up(
            move |history| {
                // Without it the next start has nothing to show until the server answers.
                if let Some(folder) = folder {
                    let _ = list.save(&folder);
                    let rows = list.by_id();
                    sweep(&folder, |name| {
                        let small = name.strip_suffix(".jpg");
                        small.is_some_and(|id| !rows.contains_key(id))
                    });
                }
                history.sync(&list, &known, now())
            },
            |captures, done| {
                if let Err(error) = done {
                    let what = "Could not update the Library.";
                    captures.shell.fail(what, error.to_string());
                }
                captures.refresh_library();
            },
        );
    }

    /// Takes captures off this computer. `safe`: those said to be erased, which the server has to
    /// confirm now; the others and what it does not confirm go to the Trash.
    pub(crate) fn clean(&self, safe: Vec<Revision>, only: Vec<Revision>) {
        let client = self.uploads.borrow().client();
        let Some(client) = client.filter(|_| !safe.is_empty()) else {
            return self.free(safe, only, None);
        };
        self.ask(client, |captures, turn, live, known, list| {
            captures.clean_read(turn, live, known, list, safe, only);
        });
    }

    pub(crate) fn clean_read(
        &self,
        turn: u64,
        live: &Live,
        known: HashSet<String>,
        list: Answer,
        safe: Vec<Revision>,
        only: Vec<Revision>,
    ) {
        let list = self.take(turn, live, known, list);
        self.free(safe, only, list);
    }

    fn free(&self, safe: Vec<Revision>, only: Vec<Revision>, list: Option<Arc<List>>) {
        self.look_up(
            move |history| {
                let trashed = history.free(&only, None, now());
                Ok(trashed + history.free(&safe, list.as_deref(), now()))
            },
            Self::cleaned,
        );
    }

    /// What is kept of one account is not for the next one.
    pub(crate) fn leave_cloud(&self) {
        let list = self.sync.borrow().list.clone();
        if list.read_at == 0 || list.read_at == self.list().read_at {
            return;
        }
        let mut sync = self.sync.borrow_mut();
        sync.list = Arc::default();
        for download in sync.downloads.values() {
            download.stop.store(true, Ordering::Relaxed);
        }
        let folder = sync.folder.clone();
        drop(sync);
        self.look_up(
            move |_| folder.map_or(Ok(()), fs::remove_dir_all),
            |captures, _| captures.refresh_library(),
        );
    }

    /// They are gone from the server: the next list says so too.
    pub(crate) fn drop_rows(&self, gone: &HashSet<String>) {
        let mut sync = self.sync.borrow_mut();
        let list = Arc::make_mut(&mut sync.list);
        let freed = |row: &Row| gone.contains(&row.public_id).then_some(row.size_bytes);
        let freed = list.rows.iter().filter_map(freed).sum();
        list.space.used = list.space.used.saturating_sub(freed);
        list.rows.retain(|row| !gone.contains(&row.public_id));
    }

    /// An upload counts before the server is read again: that waits for the Library.
    pub(crate) fn sent(&self, file: &Path) {
        let mut sync = self.sync.borrow_mut();
        let bytes = fs::metadata(file).map_or(0, |file| file.len());
        Arc::make_mut(&mut sync.list).space.used += bytes;
    }

    pub(crate) fn download(&self, ids: &[String]) {
        let Some(client) = self.uploads.borrow().client() else {
            return;
        };
        let list = self.list();
        let mut sync = self.sync.borrow_mut();
        let Some(folder) = sync.folder.clone() else {
            return;
        };
        let mut rows = Vec::new();
        for row in list.rows.iter().filter(|row| ids.contains(&row.public_id)) {
            let running = sync.downloads.get(&row.public_id);
            if running.is_some_and(|one| !matches!(one.track, Track::Failed(_))) {
                continue;
            }
            let stop = Arc::<AtomicBool>::default();
            let track = Track::Waiting;
            rows.push((row.clone(), stop.clone()));
            let download = Download { stop, track };
            sync.downloads.insert(row.public_id.clone(), download);
        }
        drop(sync);
        self.show_cloud();
        let system = self.shell.clone();
        thread::spawn(move || {
            for (row, stop) in rows {
                let mut told = 0.0;
                let moved = |done: f64| {
                    if done - told >= 0.01 {
                        told = done;
                        let id = row.public_id.clone();
                        system.post(move || {
                            S::with(|captures| captures.track(&id, Some(Track::Moving(done))));
                        });
                    }
                };
                let got = get::<S>(&folder, &row, |to| fetch(&client, &row, to, &stop, moved));
                let (list, live) = (list.clone(), client.live.clone());
                system.post(move || {
                    S::with(|captures| captures.downloaded(&list, &live, row, got));
                });
            }
        });
    }

    fn track(&self, id: &str, track: Option<Track>) {
        let mut sync = self.sync.borrow_mut();
        match (track, sync.downloads.get_mut(id)) {
            (Some(track), Some(download)) => download.track = track,
            _ => {
                sync.downloads.remove(id);
            }
        }
        drop(sync);
        self.show_cloud();
    }

    pub(crate) fn stop_download(&self, id: &str) {
        if let Some(download) = self.sync.borrow().downloads.get(id) {
            download.stop.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn downloaded(
        &self,
        list: &Arc<List>,
        live: &Live,
        mut row: Row,
        got: Result<(PathBuf, PixelSize), Failure>,
    ) {
        let id = row.public_id.clone();
        let current = self.list();
        let ours = current.account == list.account && current.server == list.server;
        match got {
            Ok((file, size)) if ours => {
                // Its link can be gone since: then it is only here.
                let latest = current.by_id().get(id.as_str()).copied();
                if let Some(latest) = latest {
                    (row.captured_at, row.updated_at) = (latest.captured_at, latest.updated_at);
                }
                let link = latest.map(|row| current.link(row, 0));
                self.look_up(
                    move |history| history.bring(link, &row, &file, size, now()),
                    move |captures, brought| {
                        let failed = brought.is_err();
                        let track = failed.then_some(Track::Failed("Download failed"));
                        captures.track(&id, track);
                        captures.refresh_library();
                        if !failed {
                            captures.tell_library(Done::Downloaded);
                        }
                    },
                );
            }
            Ok((file, _)) => {
                let _ = fs::remove_file(file);
                self.track(&id, None);
            }
            Err(Failure::Cancelled | Failure::SessionChanged) => self.track(&id, None),
            Err(why) => {
                let said = match &why {
                    Failure::Network | Failure::Foreign(_) => "Cannot reach the server",
                    Failure::Refused(Code::NotFound) => "Link removed",
                    Failure::Local(error) if error.kind() == io::ErrorKind::StorageFull => {
                        "Disk full"
                    }
                    _ => "Download failed",
                };
                self.track(&id, Some(Track::Failed(said)));
                if matches!(why, Failure::SignInRequired) {
                    self.refused(live);
                } else if matches!(
                    why,
                    Failure::Refused(Code::NotFound) | Failure::Network | Failure::Foreign(_)
                ) {
                    self.read_cloud();
                }
            }
        }
    }
}

fn sweep(folder: &Path, goes: impl Fn(&str) -> bool) {
    for file in fs::read_dir(folder).into_iter().flatten().flatten() {
        if file.file_name().to_str().is_some_and(&goes) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// The file, whole and readable, on its way into the history.
fn get<S: Shell>(
    folder: &Path,
    row: &Row,
    fetch: impl FnOnce(&Path) -> Result<(), Failure>,
) -> Result<(PathBuf, PixelSize), Failure> {
    /// Larger than any screen.
    const WHOLE: PixelSize = PixelSize {
        width: 16_384,
        height: 16_384,
    };
    let extension = row.extension().ok_or(Failure::InvalidResponse)?;
    fs::create_dir_all(folder)?;
    let file = folder.join(format!("{}-new.{extension}", row.public_id));
    let got = fetch(&file).and_then(|()| {
        let size = match extension {
            "png" => png_size(&file)?,
            _ => S::thumbnail(&file, WHOLE).image.map(|first| first.size),
        };
        size.ok_or(Failure::InvalidResponse)
    });
    match got {
        Ok(size) => Ok((file, size)),
        Err(failure) => {
            let _ = fs::remove_file(file);
            Err(failure)
        }
    }
}
