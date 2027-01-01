//! The account and the uploads in work, on the main thread.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::thread;

use super::account::{Connect, Device};
use super::server::{self, Choice, Info, Server};
use super::service::{Client, Code};
use super::ways::{self, Ways};
use super::{Credentials, Failure, Live, Notice, Order, Request, Status, Target, Track, Upload};
use crate::captures::{self, Captures, Place, Question};
use crate::geometry::PixelSize;
use crate::history::writer::{self, HandedOut, Showing};
use crate::history::{Item, Revision, UploadItem, now};
use crate::keymap::Platform;
use crate::library::{size_text, urls};
use crate::settings::window::{self, Account};
use crate::surface::{Clip, Window};

pub trait Shell: writer::Shell + Clone + Send {
    const PLATFORM: Platform;

    /// The name its user gave the computer. May block.
    fn computer() -> Option<String>;
    fn load(&self, base: &str) -> Result<Option<Device>, &'static str>;
    fn store(&self, base: &str, device: &Device) -> Result<(), &'static str>;
    fn delete(&self, base: &str) -> Result<(), &'static str>;
    /// Windows handles other messages during the call: nothing of `Captures` may be borrowed.
    fn open_browser(&self, url: &str) -> bool;
}

/// From another thread, for the main one.
pub enum Event {
    Notice(Notice),
    /// The page to sign in at.
    Browse(u64, String),
    Connected(u64, Result<(Device, String), &'static str>),
    /// Who the server at an address is.
    Met(String, String),
    Checked(u64, String, Result<Info, &'static str>),
}

/// The poster of a video fits into it: the server takes no larger one.
const POSTER: PixelSize = PixelSize {
    width: 1280,
    height: 720,
};

pub(crate) const LINK_DELETED: &str = "Link deleted";
pub(crate) const CHANGED: &str = "Capture changed. Upload it again.";
/// The link is of another server or account than the one in use.
pub(crate) const MOVED: &str = "Server or account changed";

pub struct Job<S: captures::Shell> {
    pub capture: UploadItem,
    pub place: Option<Place<S>>,
    pub clipboard: Option<isize>,
    pub expiry_days: Option<u16>,
    /// Asked for in the Library: it says there what becomes of it, for all of them at once.
    pub listed: bool,
}

/// The uploads asked for with one press in the Library.
#[derive(Default)]
pub(crate) struct Batch {
    left: Vec<u64>,
    /// Each of the revision that was asked for.
    links: Vec<(Option<Revision>, Upload)>,
    failed: usize,
    /// Edited since.
    changed: usize,
    /// The count of the clipboard at the press.
    change: isize,
}

struct Session {
    credentials: Credentials,
    email: String,
}

/// Whether the sign-in something was asked for with has ended: it must not go to the next one.
/// Without one at the press it waits for that.
pub(crate) fn is_over(live: Option<&Live>) -> bool {
    live.is_some_and(|live| !live.load(Ordering::Relaxed))
}

pub(crate) struct Owner {
    pub account: String,
    email: String,
    /// Its key.
    pub server: String,
    address: String,
}

impl Owner {
    pub fn name(&self) -> String {
        format!("{} on {}", self.email, server::host(&self.address))
    }

    pub fn owns(&self, upload: &Upload) -> bool {
        self.account == upload.account && self.server == upload.server
    }
}

type Finished<S> = (Job<S>, Result<Upload, Failure>);

struct Active<S: captures::Shell> {
    target: Target,
    live: Live,
    job: Job<S>,
    cancelled: bool,
    /// Its links go with the capture: one that still came is among them.
    deleted: bool,
}

pub struct Flow<S: captures::Shell> {
    system: S,
    heard: fn(Event),
    /// The address of the server. `None`: there is none yet, or the settings have no valid one.
    origin: Option<String>,
    /// Its key, as at the sign-in: links and list are bound to it. Empty: not known yet.
    server: String,
    ways: Arc<Ways>,
    broken: bool,
    /// Connected, as it is.
    session: Option<Session>,
    note: &'static str,
    orders: Option<Sender<Order>>,
    attempt: u64,
    check: u64,
    connecting: Option<Sender<()>>,
    waiting: Vec<Job<S>>,
    active: Vec<Active<S>>,
    /// Shared by what deletes links, from the consent to the answer of the server.
    deleting: Arc<()>,
    /// Items whose link still came under their deletion: told of when they stay.
    withheld: HashSet<u64>,
    /// By item; what failed stays until the next try.
    pub(crate) tracks: RefCell<BTreeMap<u64, Track>>,
    batches: RefCell<Vec<Batch>>,
}

impl<S: captures::Shell> Flow<S> {
    /// `heard` runs on the main thread.
    pub fn new(
        system: S,
        writer: Sender<writer::Order<S>>,
        server: &Choice,
        ways: Arc<Ways>,
        heard: fn(Event),
    ) -> Self {
        let notify = system.clone();
        let orders = super::start(
            move |save| {
                let (done, result) = mpsc::channel();
                writer
                    .send(writer::Order::SaveUpload(save, done))
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
                result.recv().map_err(|_| io::ErrorKind::BrokenPipe)?
            },
            |file| S::jpeg(&S::thumbnail(file, POSTER).image?),
            move |notice| notify.post(move || heard(Event::Notice(notice))),
        );
        let mut flow = Self::with_orders(system, server.origin(), ways, orders.ok(), heard);
        flow.broken = flow.origin.is_none() && matches!(server, Choice::Broken(_));
        flow.meet();
        flow
    }

    pub(crate) fn with_orders(
        system: S,
        origin: Option<String>,
        ways: Arc<Ways>,
        orders: Option<Sender<Order>>,
        heard: fn(Event),
    ) -> Self {
        let mut flow = Self {
            system,
            heard,
            origin,
            server: ways.known().key,
            ways,
            broken: false,
            session: None,
            note: "",
            orders,
            attempt: 0,
            check: 0,
            connecting: None,
            waiting: Vec::new(),
            active: Vec::new(),
            deleting: Arc::default(),
            withheld: HashSet::new(),
            tracks: RefCell::default(),
            batches: RefCell::default(),
        };
        flow.load();
        flow
    }

    fn base(&self) -> &str {
        self.origin.as_deref().unwrap_or_default()
    }

    fn load(&mut self) {
        if self.origin.is_none() || self.server.is_empty() {
            return;
        }
        match self.system.load(&self.server) {
            Ok(Some(device)) => self.sign_in(device),
            Ok(None) => {}
            Err(error) => self.note = error,
        }
    }

    /// A sign-in can be there for a server whose key was not asked yet, or got lost.
    fn meet(&self) {
        let Some(address) = self.origin.clone().filter(|_| self.server.is_empty()) else {
            return;
        };
        let (system, heard, ways) = (self.system.clone(), self.heard, self.ways.clone());
        thread::spawn(move || {
            if let Ok(server) = ways.meet(&address) {
                system.post(move || heard(Event::Met(address, server)));
            }
        });
    }

    fn met(&mut self, address: &str, server: String) {
        if self.origin.as_deref() == Some(address) && self.server.is_empty() {
            self.server = server;
            self.load();
        }
    }

    /// The device of the server before stays: it is signed in again when the user goes back.
    fn enter(&mut self, server: &Choice, key: &str) {
        let origin = server.origin();
        self.broken = origin.is_none() && matches!(server, Choice::Broken(_));
        if origin == self.origin && (key == self.server || key.is_empty()) {
            return;
        }
        // Without one before, the uploads wait for this one.
        if self.origin.is_some() {
            self.cancel_connect();
        }
        self.origin = origin;
        self.ways.enter(self.base(), key);
        self.server = key.into();
        self.note = "";
        self.end();
        self.send(Order::SignIn(None));
        self.load();
        self.meet();
    }

    fn check(&mut self, address: String) {
        self.check += 1;
        let (id, system, heard) = (self.check, self.system.clone(), self.heard);
        thread::spawn(move || {
            let result = ways::identify(&address, ways::FIRST);
            system.post(move || heard(Event::Checked(id, address, result)));
        });
    }

    pub fn account(&self) -> (Account, String) {
        let account = if self.connecting.is_some() {
            Account::Connecting
        } else if let Some(session) = &self.session {
            Account::Connected(session.email.clone())
        } else {
            Account::Disconnected
        };
        (account, self.note.into())
    }

    /// `false`: it is not about the account.
    pub fn command(&mut self, command: &window::Command) -> bool {
        match command {
            window::Command::Connect => self.connect(),
            window::Command::CancelConnect => self.cancel_connect(),
            window::Command::Disconnect => self.disconnect(),
            _ => return false,
        }
        true
    }

    fn connect(&mut self) {
        if self.connecting.is_some() || self.session.is_some() || self.origin.is_none() {
            return;
        }
        let result = self.start_connect();
        if let Err(message) = result {
            self.note = message;
        }
    }

    fn start_connect(&mut self) -> Result<(), &'static str> {
        if self.orders.is_none() {
            return Err(concat!(
                "Upload unavailable. Restart ",
                env!("APP_NAME"),
                "."
            ));
        }
        self.attempt += 1;
        let id = self.attempt;
        let (cancel, cancelled) = mpsc::channel();
        let (system, heard, ways) = (self.system.clone(), self.heard, self.ways.clone());
        thread::Builder::new()
            .name("connect".into())
            .spawn(move || {
                let base = ways.reach();
                let result = ways.meet(&base).and_then(|server| {
                    let connect = Connect::bind(base, S::PLATFORM, S::computer());
                    let connect = connect.map_err(|_| "Could not start the browser connection.");
                    let (connect, url) = connect?;
                    system.post(move || heard(Event::Browse(id, url)));
                    Ok((connect.wait(cancelled)?, server))
                });
                system.post(move || heard(Event::Connected(id, result)));
            })
            .map_err(|_| "Could not start the browser connection.")?;
        self.note = "";
        self.connecting = Some(cancel);
        Ok(())
    }

    fn awaits(&self, attempt: u64) -> bool {
        self.attempt == attempt && self.connecting.is_some()
    }

    fn not_browsed(&mut self, id: u64) {
        if self.awaits(id) {
            self.connecting = None;
            self.note = "Could not open your browser.";
            self.fail_waiting("Not uploaded");
        }
    }

    pub fn cancel_connect(&mut self) {
        if self.connecting.take().is_some() {
            self.note = "Connection canceled.";
        }
        self.fail_waiting("Not uploaded");
    }

    /// `shows`: no draft hides the item.
    fn connected(
        &mut self,
        id: u64,
        result: Result<(Device, String), &'static str>,
        shows: impl Fn(&Item) -> bool,
    ) {
        if self.attempt != id || self.connecting.take().is_none() {
            return;
        }
        match result.and_then(|(device, server)| {
            self.system.store(&server, &device)?;
            Ok((device, server))
        }) {
            Ok((device, server)) => {
                self.server = server;
                self.sign_in(device);
                if self.session.is_some() {
                    for job in std::mem::take(&mut self.waiting) {
                        if shows(&job.capture.item) {
                            self.start(job);
                        } else {
                            self.lost(&job, CHANGED);
                        }
                    }
                }
            }
            Err(message) => {
                self.note = message;
                self.fail_waiting("Not uploaded");
            }
        }
    }

    /// What was begun with this sign-in ends with it.
    fn end(&mut self) {
        if let Some(session) = self.session.take() {
            session.credentials.live.store(false, Ordering::Relaxed);
        }
    }

    fn sign_in(&mut self, device: Device) {
        self.end();
        let Some(origin) = self.origin.clone() else {
            return;
        };
        let credentials = device.credentials(origin, self.server.clone(), self.ways.clone());
        if !self.send(Order::SignIn(Some(credentials.clone()))) {
            self.note = concat!("Upload unavailable. Restart ", env!("APP_NAME"), ".");
            self.fail_waiting("Not uploaded");
            return;
        }
        self.note = "";
        self.session = Some(Session {
            credentials,
            email: device.email,
        });
    }

    fn disconnect(&mut self) {
        if let Err(message) = self.system.delete(&self.server) {
            self.note = message;
            return;
        }
        self.end();
        self.send(Order::Disconnect);
        // Without the network it stays there.
        self.note = "Still on the web? Disconnect it under Devices.";
    }

    /// To ask the server something beside the uploads, on another thread.
    pub(crate) fn credentials(&self) -> Option<Credentials> {
        let session = self.session.as_ref();
        // The tests of the flow have no server.
        let session = session.filter(|_| !cfg!(test));
        session.map(|session| session.credentials.clone())
    }

    pub(crate) fn live(&self) -> Option<Live> {
        let session = self.session.as_ref();
        session.map(|session| session.credentials.live.clone())
    }

    pub(crate) fn deleting(&self) -> Arc<()> {
        self.deleting.clone()
    }

    pub(crate) fn client(&self) -> Option<Client> {
        self.credentials().map(Client::new)
    }

    pub(crate) fn begin(&self, ids: Vec<u64>, change: isize) {
        if !ids.is_empty() {
            self.batches.borrow_mut().push(Batch {
                left: ids,
                change,
                ..Batch::default()
            });
        }
    }

    fn is_asked(&self, id: u64) -> bool {
        let batches = self.batches.borrow();
        batches.iter().any(|batch| batch.left.contains(&id))
    }

    /// The batches of which all is settled.
    fn finished(&self) -> Vec<Batch> {
        let mut batches = self.batches.borrow_mut();
        batches
            .extract_if(.., |batch| batch.left.is_empty())
            .collect()
    }

    /// `None`: it was cancelled.
    pub(crate) fn settle(&self, id: u64, result: Option<Result<Upload, &'static str>>) {
        let mut tracks = self.tracks.borrow_mut();
        match &result {
            Some(Err(why)) => tracks.insert(id, Track::Failed(why)),
            _ => tracks.remove(&id),
        };
        let mut batches = self.batches.borrow_mut();
        let Some(batch) = batches.iter_mut().find(|batch| batch.left.contains(&id)) else {
            return;
        };
        batch.left.retain(|one| *one != id);
        match result {
            Some(Ok(link)) => {
                let revision = Revision {
                    item: id,
                    output: link.output_rev,
                };
                batch.links.push((Some(revision), link));
            }
            Some(Err(_)) => batch.failed += 1,
            None => {}
        }
    }

    fn lost(&self, job: &Job<S>, message: &'static str) {
        self.settle(job.capture.item.meta.created_at, Some(Err(message)));
        if !job.listed || job.place.as_ref().is_some_and(Place::is_open) {
            self.failed(job.place.as_ref(), message);
        }
    }

    fn failed(&self, place: Option<&Place<S>>, message: &'static str) {
        if let Some(place) = place.filter(|place| place.is_open()) {
            place.tell(Status::Failed(message));
        } else {
            let system = self.system.clone();
            self.system.post(move || {
                system.present(move |captures| {
                    let question = Question {
                        title: message.into(),
                        details: "It is saved in the Library. Upload it again from there.".into(),
                        act: "Open Library",
                        more: None,
                        leave: "Close",
                        careful: false,
                    };
                    if captures.shell.ask(&question) {
                        captures.open_library();
                    }
                });
            });
        }
    }

    fn needs_server(&self) -> bool {
        self.origin.is_none() && !self.broken
    }

    fn needs_connect(&self) -> bool {
        self.session.is_none() && self.connecting.is_none()
    }

    fn request(&mut self, job: Job<S>) {
        let id = job.capture.item.meta.created_at;
        self.tracks.borrow_mut().insert(id, Track::Waiting);
        if self.session.is_some() {
            self.start(job);
        } else if self.connecting.is_some() || self.needs_server() {
            if let Some(place) = &job.place {
                place.tell(Status::Connecting);
            }
            self.waiting.push(job);
        } else {
            self.lost(&job, "Not uploaded");
        }
    }

    fn start(&mut self, job: Job<S>) {
        let item = &job.capture.item;
        let session = self.session.as_ref().expect("signed in");
        let live = session.credentials.live.clone();
        let target = Target {
            output: job.capture.file.clone(),
            output_rev: item.meta.rev,
            account: session.credentials.account.clone(),
        };
        let order = Order::Upload(Request {
            target: target.clone(),
            captured_at: item.meta.captured(),
            expires_in_days: job.expiry_days,
        });
        if self.send(order) {
            if let Some(place) = &job.place {
                place.tell(Status::Uploading(0.0));
            }
            self.active.push(Active {
                target,
                live,
                job,
                cancelled: false,
                deleted: false,
            });
        } else {
            self.lost(&job, "Upload unavailable.");
        }
    }

    /// The only rule for a new revision, or none, of an item: its uploads end without a link.
    /// `true`: there were some.
    pub(crate) fn edited(&mut self, id: u64) -> bool {
        self.settle(id, None);
        for batch in self.batches.borrow_mut().iter_mut() {
            let before = batch.links.len();
            let is_other = |revision: &Option<Revision>| revision.is_none_or(|one| one.item != id);
            batch.links.retain(|(revision, _)| is_other(revision));
            batch.changed += before - batch.links.len();
        }
        let waiting = self.waiting.len();
        self.waiting
            .retain(|job| job.capture.item.meta.created_at != id);
        let mut cancelled = self.waiting.len() != waiting;
        for active in &mut self.active {
            if active.job.capture.item.meta.created_at == id && !active.cancelled {
                if let Some(orders) = &self.orders {
                    let _ = orders.send(Order::Cancel(active.target.clone()));
                }
                active.cancelled = true;
                cancelled = true;
            }
        }
        if cancelled {
            writer::changed(&self.system);
        }
        cancelled
    }

    /// The capture goes; `everywhere`: with its links.
    pub(crate) fn discard(&mut self, id: u64, everywhere: bool) {
        self.edited(id);
        self.withheld.remove(&id);
        for active in &mut self.active {
            active.deleted |= everywhere && active.job.capture.item.meta.created_at == id;
        }
    }

    /// The Trash has refused it. `true`: its canceled upload is online all the same.
    fn stays(&mut self, id: u64) -> bool {
        for active in &mut self.active {
            active.deleted &= active.job.capture.item.meta.created_at != id;
        }
        self.withheld.remove(&id)
    }

    /// `now`: of the server.
    fn cached<'a>(&self, item: &'a Item, now: u64) -> Option<&'a Upload> {
        item.reusable_upload(
            &self.session.as_ref()?.credentials.account,
            &self.server,
            now,
        )
    }

    fn owns(&self, upload: &Upload) -> bool {
        self.owner().is_some_and(|owner| owner.owns(upload))
    }

    /// What `owns` compares, for the thread of the writer.
    pub(crate) fn owner(&self) -> Option<Owner> {
        let Session { credentials, email } = self.session.as_ref()?;
        Some(Owner {
            account: credentials.account.clone(),
            email: email.clone(),
            server: self.server.clone(),
            address: self.base().into(),
        })
    }

    pub fn has_work(&self) -> bool {
        !self.waiting.is_empty() || !self.active.is_empty()
    }

    /// For a server or a sign-in.
    pub(crate) fn waits(&self) -> bool {
        !self.waiting.is_empty()
    }

    fn notice(&mut self, notice: Notice) -> Option<Finished<S>> {
        let target = match &notice {
            Notice::Progress(target, ..)
            | Notice::LinkReady(target, _)
            | Notice::Failed(target, _) => target,
        };
        let position = self
            .active
            .iter()
            .position(|active| &active.target == target)?;
        if matches!(notice, Notice::Failed(_, Failure::SignInRequired))
            && !is_over(Some(&self.active[position].live))
        {
            self.refused();
        }
        if let Notice::Progress(_, sent, total) = notice {
            let active = &self.active[position];
            if !active.cancelled {
                let done = sent as f64 / total as f64;
                let id = active.job.capture.item.meta.created_at;
                self.tracks.borrow_mut().insert(id, Track::Moving(done));
                if let Some(place) = &active.job.place {
                    place.tell(Status::Uploading(done));
                }
            }
            return None;
        }
        let active = self.active.remove(position);
        if active.cancelled {
            if active.deleted && matches!(notice, Notice::LinkReady(..)) {
                let item = &active.job.capture.item;
                self.withheld.insert(item.meta.created_at);
            }
            return None;
        }
        let result = match notice {
            Notice::LinkReady(_, link) if self.owns(&link) => Ok(link),
            Notice::LinkReady(..) => Err(Failure::SessionChanged),
            Notice::Failed(_, failure) => Err(failure),
            Notice::Progress(..) => unreachable!(),
        };
        Some((active.job, result))
    }

    fn is_deleted(&self, target: &Target) -> bool {
        let mut active = self.active.iter();
        active.any(|active| active.target == *target && active.deleted)
    }

    fn refused(&mut self) {
        self.end();
        let _ = self.system.delete(&self.server);
        self.note = Failure::SignInRequired.message();
    }

    pub(crate) fn uploading(&self, id: u64) -> bool {
        self.waiting
            .iter()
            .any(|job| job.capture.item.meta.created_at == id)
            || self
                .active
                .iter()
                .any(|active| active.job.capture.item.meta.created_at == id && !active.cancelled)
    }

    /// Cancelled, but its request has not returned: the same revision cannot start again yet.
    fn stopping(&self, revision: Revision) -> bool {
        self.active
            .iter()
            .any(|active| active.cancelled && Revision::from(&active.job.capture.item) == revision)
    }

    fn send(&self, order: Order) -> bool {
        self.orders
            .as_ref()
            .is_some_and(|orders| orders.send(order).is_ok())
    }

    fn fail_waiting(&mut self, message: &'static str) {
        for job in std::mem::take(&mut self.waiting) {
            self.lost(&job, message);
        }
    }
}

impl<S: captures::Shell> Captures<S> {
    /// The link takes the place of what is on the clipboard at `change`. `expected`: only this
    /// revision. `reuse`: an old link will do.
    /// `file`: of `expected`. `live`: of the sign-in at the press.
    pub(crate) fn upload(
        &self,
        expected: Revision,
        change: Option<isize>,
        reuse: bool,
        file: HandedOut,
        live: Option<Live>,
    ) {
        if self.uploads.borrow().broken {
            return self.wrong_server();
        }
        let promise = self.promise();
        self.send(writer::Order::UploadItem {
            id: expected.item,
            shown: self.place(expected.item).is_some(),
            found: Box::new(move |found| {
                let _promise = promise;
                S::with(|captures| match found {
                    _ if is_over(live.as_ref()) => {
                        let why = Failure::SessionChanged.message();
                        let place = captures.place(expected.item);
                        captures.uploads.borrow().failed(place.as_ref(), why);
                    }
                    Ok(Some((mut capture, showing))) => {
                        capture.file = file.map_or(capture.file, |(file, _)| file);
                        captures.request_upload(expected, capture, showing, change, reuse);
                    }
                    Ok(None) | Err(_) => captures
                        .shell
                        .fail("Could not read the capture.", "Try again.".into()),
                });
                S::with(|captures| writer::changed(&captures.shell));
            }),
        });
    }

    fn request_upload(
        &self,
        expected: Revision,
        capture: UploadItem,
        showing: Option<Showing<S>>,
        clipboard: Option<isize>,
        reuse: bool,
    ) {
        let (item, revision) = (&capture.item, Revision::from(&capture.item));
        let id = revision.item;
        if self.uploads.borrow().uploading(id) {
            return;
        }
        if self.uploads.borrow().stopping(revision) {
            return self.shell.fail(
                "The previous upload is still stopping.",
                "Try again in a moment.".into(),
            );
        }
        if expected != revision || !self.shows(item) {
            return self.uploads.borrow().failed(None, CHANGED);
        }
        let place = self.place(id).or_else(|| {
            let display = self.shell.display()?;
            Some(match showing? {
                Showing::Recording(opened) => {
                    Place::Trim(self.show_recording(display, id, *opened)?)
                }
                Showing::Window(opened) => Place::Editor(self.show(display, *opened)?),
            })
        });
        let online = self.list().time(now());
        let cached = self.uploads.borrow().cached(item, online).cloned();
        let job = Job {
            capture,
            place,
            clipboard,
            expiry_days: self.shell.expiry_days(),
            listed: false,
        };
        if let Some(link) = cached.filter(|_| reuse) {
            return self.uploaded(&job, link);
        }
        self.sign_in();
        self.uploads.borrow_mut().request(job);
        writer::changed(&self.shell);
    }

    fn wrong_server(&self) {
        self.shell.present(|captures| {
            let question = Question {
                title: "Not uploaded: the server address is invalid.".into(),
                details: String::new(),
                act: "Enter Address",
                more: None,
                leave: "Close",
                careful: false,
            };
            if captures.shell.ask(&question) {
                captures.shell.show_server();
            }
        });
    }

    /// From the Library: no window opens.
    pub(crate) fn upload_all(&self, revisions: Vec<Revision>) {
        if self.uploads.borrow().broken {
            return self.wrong_server();
        }
        let busy = |revision: &Revision| {
            let uploads = self.uploads.borrow();
            uploads.uploading(revision.item) || uploads.is_asked(revision.item)
        };
        let revisions: Vec<_> = revisions.into_iter().filter(|one| !busy(one)).collect();
        let live = self.uploads.borrow().live();
        let ids = revisions.iter().map(|revision| revision.item).collect();
        self.uploads.borrow().begin(ids, self.shell.change());
        let promise = self.promise();
        self.look_up(
            move |history| {
                let cuts = history.unmade(&revisions);
                let one = |revision: Revision| (revision, history.item_of(revision));
                Ok((cuts, revisions.into_iter().map(one).collect::<Vec<_>>()))
            },
            move |captures, found| {
                let _promise = promise;
                let (cuts, found) = found.unwrap_or_default();
                captures.make_again(cuts);
                let over = is_over(live.as_ref());
                if !over {
                    captures.sign_in();
                }
                for (revision, capture) in found {
                    let mut uploads = captures.uploads.borrow_mut();
                    match capture {
                        _ if over => {
                            let why = Failure::SessionChanged.message();
                            uploads.settle(revision.item, Some(Err(why)));
                        }
                        Ok(Some(capture))
                            if captures.shows(&capture.item) && !uploads.stopping(revision) =>
                        {
                            uploads.request(Job {
                                capture,
                                place: captures.place(revision.item),
                                clipboard: None,
                                expiry_days: captures.shell.expiry_days(),
                                listed: true,
                            });
                        }
                        // A cut that is made again first.
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            uploads.settle(revision.item, None);
                        }
                        _ => uploads.settle(revision.item, Some(Err(CHANGED))),
                    }
                }
                captures.report();
                writer::changed(&captures.shell);
            },
        );
    }

    /// Tells the Library what goes on, and gives out the links of a finished batch.
    pub(crate) fn report(&self) {
        self.show_cloud();
        let finished = self.uploads.borrow().finished();
        for batch in finished {
            let count = batch.links.len();
            let asked = batch.links.clone();
            self.current_links(batch.links, move |captures, links| {
                let changed = batch.changed + count - links.len();
                let copied =
                    (!links.is_empty()).then(|| captures.shell.replace(batch.change, urls(&links)));
                let copied = copied.and_then(|copied| copied.ok().flatten());
                let given = asked
                    .iter()
                    .filter(|(_, link)| links.iter().any(|one| one.is(link)));
                let ids = given.map(|(revision, _)| Some(revision.as_ref()?.item));
                if let Some(ids) = ids.collect() {
                    captures.put(ids, copied);
                }
                captures.compare_links();
                let said = links.len() + batch.failed + changed > 0;
                if let Some(library) = captures.library().filter(|_| said) {
                    library.update(|library| {
                        library.uploaded(links.len(), batch.failed, changed, copied.is_some())
                    });
                }
            });
        }
    }

    /// The only way of links to the clipboard, but for that of an upload that has just ended: those
    /// of the account in use that the capture still has, for what it shows now, as the server has
    /// them now.
    pub(crate) fn current_links(
        &self,
        links: Vec<(Option<Revision>, Upload)>,
        done: impl FnOnce(&Self, Vec<Upload>) + Send + 'static,
    ) {
        self.look_up(
            move |history| {
                let now = |(revision, link): (Option<Revision>, Upload)| {
                    let Some(revision) = revision else {
                        return Some((None, link));
                    };
                    let item = history.find(revision.item)?;
                    if Revision::from(item) != revision {
                        return None;
                    }
                    let same = |one: &&Upload| one.output_rev == link.output_rev && one.is(&link);
                    let link = item.meta.uploads.iter().find(same)?;
                    Some((Some(item.clone()), link.clone()))
                };
                Ok(links.into_iter().filter_map(now).collect::<Vec<_>>())
            },
            move |captures, found| {
                let now = captures.list().time(now());
                let found = found.unwrap_or_default().into_iter();
                let links = found.filter(|(item, link)| {
                    let shown = item.as_ref().is_none_or(|item| captures.shows(item));
                    shown && link.expires_at > now && captures.uploads.borrow().owns(link)
                });
                let links = links.map(|(_, link)| link).collect();
                done(captures, links);
            },
        );
    }

    pub(crate) fn connect_library(&self) {
        self.sign_in();
        self.report();
    }

    fn sign_in(&self) {
        if !self.uploads.borrow().needs_connect() {
            return;
        }
        self.shell.cancel();
        if self.uploads.borrow().needs_server() {
            return self.shell.show_server();
        }
        self.shell.show_account();
        self.uploads.borrow_mut().connect();
        self.refresh_account();
    }

    fn go_on(&self) {
        let waiting = std::mem::take(&mut self.uploads.borrow_mut().waiting);
        if waiting.is_empty() {
            return;
        }
        self.sign_in();
        for mut job in waiting {
            // The one it was asked with can be over the limit of this server.
            job.expiry_days = self.shell.expiry_days();
            let shown = self.shows(&job.capture.item);
            let mut uploads = self.uploads.borrow_mut();
            if shown {
                uploads.request(job);
            } else {
                uploads.lost(&job, CHANGED);
            }
        }
    }

    /// `false`: a window of the item has a draft with something else.
    pub(crate) fn shows(&self, item: &Item) -> bool {
        let id = item.meta.created_at;
        let mut shows = true;
        if let Some(trim) = self.trimmers.get(id) {
            trim.update(|trim| {
                shows = trim.shows(item.meta.trim);
                Vec::new()
            });
        } else if let Some(editor) = self.editors.get(id) {
            editor.update(|editor| {
                shows = editor.shows(&item.meta.document);
                Vec::new()
            });
        }
        shows
    }

    pub(crate) fn heard(&self, event: Event) {
        if !matches!(event, Event::Notice(Notice::Progress(..))) {
            writer::changed(&self.shell);
        }
        match event {
            Event::Connected(id, result) => {
                let shows = |item: &Item| self.shows(item);
                self.uploads.borrow_mut().connected(id, result, shows);
                self.refresh_account();
            }
            Event::Notice(notice) => self.notified(notice),
            Event::Met(address, server) => {
                self.uploads.borrow_mut().met(&address, server);
                self.refresh_account();
            }
            Event::Browse(id, url) => {
                let asked = self.uploads.borrow().awaits(id);
                if asked && !self.shell.open_browser(&url) {
                    self.uploads.borrow_mut().not_browsed(id);
                }
                self.refresh_account();
            }
            Event::Checked(id, address, result) => {
                if self.uploads.borrow().check == id {
                    self.checked(address, result);
                }
            }
        }
        self.report();
    }

    fn checked(&self, address: String, result: Result<Info, &'static str>) {
        let entered = result.map_err(String::from).and_then(|info| {
            self.enter(
                Some(Server {
                    key: info.key.clone(),
                    address,
                    name: info.name,
                    max_file_bytes: info.max_file_bytes,
                    max_expiry_days: info.max_expiry_days,
                }),
                &info.key,
            )
        });
        let known = entered.is_ok();
        self.shell.server_checked(Some(entered));
        if known {
            self.go_on();
        }
    }

    /// `None`: the built-in one. An upload would go on to the server before.
    fn enter(&self, server: Option<Server>, key: &str) -> Result<(), String> {
        let recording = self.recording.borrow().is_active();
        let busy = recording || self.uploading();
        if busy && !self.uploads.borrow().needs_server() {
            return Err("Wait until the recording or upload is finished, then try again.".into());
        }
        let known = server.clone().map_or(Choice::BuiltIn, Choice::Own);
        self.shell.set_server(server)?;
        self.uploads.borrow_mut().enter(&known, key);
        self.refresh_account();
        Ok(())
    }

    fn tell_published(&self) {
        self.shell.fail(
            "The upload finished before it could be canceled.",
            "The previous version is online. You can delete it on the web.".into(),
        );
    }

    /// Those of `ids` that the Trash has refused.
    pub(crate) fn uploads_stay(&self, ids: Vec<u64>) {
        self.look_up(
            move |history| {
                let left = history.items().iter().map(|item| item.meta.created_at);
                Ok(left.filter(|id| ids.contains(id)).collect::<Vec<_>>())
            },
            |captures, left| {
                for id in left.into_iter().flatten() {
                    let online = captures.uploads.borrow_mut().stays(id);
                    if online {
                        captures.tell_published();
                    }
                }
            },
        );
    }

    fn notified(&self, notice: Notice) {
        let refused = matches!(notice, Notice::Failed(_, Failure::SignInRequired));
        let online = match &notice {
            Notice::Failed(_, Failure::MayBeOnline(link)) => Some(link.clone()),
            _ => None,
        };
        let published = match &notice {
            Notice::LinkReady(target, _) => !self.uploads.borrow().is_deleted(target),
            _ => false,
        };
        let finished = self.uploads.borrow_mut().notice(notice);
        if refused {
            self.refresh_account();
        }
        let Some((job, result)) = finished else {
            if let Some(link) = online {
                let why = if self.uploads.borrow().owns(&link) {
                    Failure::Cancelled
                } else {
                    Failure::SessionChanged
                };
                self.shell
                    .present(move |captures| captures.offer_deletion(vec![link], &why));
            } else if published {
                self.tell_published();
            }
            return;
        };
        match result {
            Ok(link) => {
                self.sent(&job.capture.file);
                self.refresh_library();
                self.uploaded(&job, link);
                self.read_cloud();
            }
            Err(failure) => match self.place(job.capture.item.meta.created_at) {
                Some(place) if refused => {
                    let id = job.capture.item.meta.created_at;
                    self.uploads
                        .borrow()
                        .settle(id, Some(Err(failure.message())));
                    place.tell(Status::Refused(job.clipboard));
                }
                place if matches!(failure, Failure::Full { .. }) => {
                    let id = job.capture.item.meta.created_at;
                    self.uploads
                        .borrow()
                        .settle(id, Some(Err(failure.message())));
                    if let Some(place) = place {
                        place.tell(Status::Failed(failure.message()));
                    }
                    self.shell
                        .present(move |captures| captures.offer_space(&failure));
                }
                _ => self.uploads.borrow().lost(&job, failure.message()),
            },
        }
    }

    fn uploaded(&self, job: &Job<S>, link: Upload) {
        let item = &job.capture.item;
        if !self.shows(item) {
            return self.uploads.borrow().lost(job, CHANGED);
        }
        let revision = Revision::from(item);
        let settled = Some(Ok(link.clone()));
        self.uploads.borrow().settle(revision.item, settled);
        if job.listed {
            if let Some(place) = self.place(revision.item) {
                let receipt = None;
                place.tell(Status::Linked { link, receipt });
            }
            return;
        }
        let text = Clip::Text(link.url.clone());
        let copied = job.clipboard.map(|at| self.shell.replace(at, text));
        // Refused, it is offered as well.
        let receipt = copied.and_then(|copied| copied.ok().flatten());
        self.put(vec![revision.item], receipt);
        self.compare_links();
        if let Some(place) = self.place(revision.item) {
            place.tell(Status::Linked { link, receipt });
        } else if receipt.is_none() {
            let file = job.capture.file.clone();
            self.shell
                .present(move |captures| captures.offer_link(&file, revision, &link));
        }
    }

    fn offer_space(&self, failure: &Failure) {
        let Failure::Full {
            used,
            limit,
            needed,
        } = *failure
        else {
            return;
        };
        let (file, whole) = (size_text(needed), size_text(limit));
        // Then no deletion helps.
        let never = needed > limit;
        let details = if never {
            format!(
                "This file is {file}, more than your {whole} Cloud limit. Ask your server \
                 administrator for more. It is saved in the Library."
            )
        } else {
            format!(
                "This file is {file}, and {} of {whole} is free. Delete links you no longer need \
                 and upload it again. It is saved in the Library.",
                size_text(limit.saturating_sub(used))
            )
        };
        let asked = self.shell.ask(&Question {
            title: "Not enough Cloud storage.".into(),
            details,
            act: if never { "Open Library" } else { "Open Web" },
            more: None,
            leave: "Close",
            careful: false,
        });
        if asked && never {
            self.open_library();
        } else if asked {
            self.account(&window::Command::OpenWeb);
        }
    }

    fn offer_link(&self, file: &Path, revision: Revision, link: &Upload) {
        let name = file.file_name().unwrap_or_default();
        let asked = self.shell.ask(&Question {
            title: "Upload complete".into(),
            details: name.to_string_lossy().into(),
            act: "Copy Link",
            more: None,
            leave: "Close",
            careful: false,
        });
        if !asked {
            return;
        }
        // Edits go on while the question is open: this one can be from before a redaction.
        self.copy_link(revision, link.clone());
    }

    /// Never uploads: the link that was shown, or none.
    pub(crate) fn copy_link(&self, revision: Revision, link: Upload) {
        let change = self.shell.change();
        self.current_links(
            vec![(Some(revision), link.clone())],
            move |captures, links| {
                let place = captures.place(revision.item);
                let Some(current) = links.first().cloned() else {
                    let uploads = captures.uploads.borrow();
                    let why = if uploads.owns(&link) { CHANGED } else { MOVED };
                    return uploads.failed(place.as_ref(), why);
                };
                match captures.shell.replace(change, urls(&links)) {
                    Ok(receipt) => {
                        captures.put(vec![revision.item], receipt);
                        captures.compare_links();
                        if let Some(place) = place {
                            let link = current;
                            place.tell(Status::Linked { link, receipt });
                        }
                    }
                    Err(why) => captures.shell.fail("Could not copy the link.", why),
                }
            },
        );
    }

    /// Takes the links of `ids`, which are deleted here next, and `rows` off the server.
    pub(crate) fn order_deletion(&self, links: Vec<Upload>) {
        if links.is_empty() {
            return;
        }
        let system = self.shell.clone();
        let all = links.clone();
        let (deleting, live) = {
            let uploads = self.uploads.borrow();
            (uploads.deleting(), uploads.live())
        };
        let done = Box::new(move |left: Vec<Upload>, why| {
            system.post(move || {
                drop(deleting);
                S::with(|captures| {
                    if let (Some(Failure::SignInRequired), Some(live)) = (&why, &live) {
                        captures.refused(live);
                    }
                    captures.links_deleted(all, left, why);
                });
            });
        });
        if !self
            .uploads
            .borrow()
            .send(Order::Delete(links.clone(), done))
        {
            self.links_deleted(links.clone(), links, Some(Failure::Cancelled));
        }
    }

    fn links_deleted(&self, all: Vec<Upload>, left: Vec<Upload>, why: Option<Failure>) {
        let gone: Vec<_> = all
            .into_iter()
            .filter(|link| !left.contains(link))
            .collect();
        if !gone.is_empty() {
            let ids = gone.iter().map(|link| link.public_id.clone()).collect();
            self.drop_rows(&ids);
            self.look_up(
                move |history| history.forget_links(&gone),
                |captures, changed| {
                    captures.refresh_library();
                    captures.read_cloud();
                    match changed {
                        Ok(changed) => {
                            for id in changed {
                                let uploading = captures.uploads.borrow().uploading(id);
                                if let Some(place) = captures.place(id).filter(|_| !uploading) {
                                    place.tell(Status::Failed(LINK_DELETED));
                                }
                            }
                        }
                        Err(error) => captures.shell.fail(
                            "The link was deleted, but the Library may still show it.",
                            error.to_string(),
                        ),
                    }
                },
            );
        }
        let Some(why) = why else { return };
        self.shell
            .present(move |captures| captures.offer_deletion(left, &why));
    }

    /// The server does not know the device of this sign-in any more.
    pub(crate) fn refused(&self, live: &Live) {
        let mut uploads = self.uploads.borrow_mut();
        if !is_over(Some(live)) {
            uploads.refused();
            uploads.send(Order::SignIn(None));
        }
        drop(uploads);
        self.refresh_account();
    }

    fn offer_deletion(&self, left: Vec<Upload>, why: &Failure) {
        let (reason, again) = match why {
            Failure::Network | Failure::Foreign(_) => ("The server cannot be reached.", true),
            Failure::SignInRequired => ("Access to the server expired or was revoked.", false),
            Failure::OtherAccount | Failure::SessionChanged => {
                ("The server or the account changed.", false)
            }
            Failure::Unfit(_) | Failure::Refused(Code::UnsupportedVersion) => (why.message(), true),
            _ => ("The server did not delete it.", true),
        };
        let one = left.len() == 1;
        let answer = self.shell.ask(&Question {
            title: if one {
                "The link may still work.".into()
            } else {
                format!("{} links may still work.", left.len())
            },
            details: format!(
                "{reason} You can also delete {} on the web.",
                if one { "it" } else { "them" }
            ),
            act: if again { "Try Again" } else { "Open Web" },
            more: None,
            leave: "Close",
            careful: false,
        });
        if answer && again {
            self.order_deletion(left);
        } else if answer {
            self.account(&window::Command::OpenWeb);
        }
    }

    /// `false`: it is not about the account.
    pub fn account(&self, command: &window::Command) -> bool {
        match command {
            window::Command::CheckServer(typed) => {
                let answer = match server::address(typed) {
                    Ok(address) => {
                        self.uploads.borrow_mut().check(address);
                        None
                    }
                    Err(why) => Some(Err(why.into())),
                };
                self.shell.server_checked(answer);
                return true;
            }
            window::Command::DefaultServer => {
                // An answer on its way must not undo it.
                self.uploads.borrow_mut().check += 1;
                self.shell.server_checked(Some(self.enter(None, "")));
                return true;
            }
            window::Command::ResetSettings => return !self.may_reset(),
            // Also when the settings close: nobody sees what the answer would change.
            window::Command::CancelConnect => {
                self.uploads.borrow_mut().check += 1;
                self.shell.server_checked(Some(Ok(())));
            }
            _ => {}
        }
        if matches!(command, window::Command::OpenWeb) {
            self.open_web();
            self.refresh_account();
            return true;
        }
        let done = self.uploads.borrow_mut().command(command);
        if done {
            self.refresh_account();
        }
        done
    }

    fn open_web(&self) {
        let page = {
            let uploads = self.uploads.borrow();
            if uploads.origin.is_none() {
                return;
            }
            format!("{}/library", uploads.ways.known().base())
        };
        if !self.shell.open_browser(&page) {
            self.uploads.borrow_mut().note = "Could not open the server web page.";
        }
    }

    /// `true`: the settings are to be reset now.
    fn may_reset(&self) -> bool {
        let asked = self.shell.ask(&Question {
            title: "Reset all settings?".into(),
            details: "Shortcuts, tools, recording options, and the server are reset. Captures, \
                      retention, and sign-in stay."
                .into(),
            act: "Reset",
            more: None,
            leave: "Cancel",
            careful: true,
        });
        if !asked {
            return false;
        }
        self.uploads.borrow_mut().check += 1;
        let entered = self.enter(None, "");
        let done = entered.is_ok();
        self.shell.server_checked(Some(entered));
        done
    }

    pub fn refresh_account(&self) {
        let (account, note) = self.uploads.borrow().account();
        self.shell.account(account, note);
        writer::changed(&self.shell);
        self.leave_cloud();
        self.show_cloud();
        if self.list().read_at == 0 {
            self.read_cloud();
        }
    }

    /// `false`: the user stays.
    pub fn may_quit(&self) -> bool {
        // Its upload starts only after the export.
        let trimming = self.trimmers.items().iter().any(|id| self.trimming(*id));
        if trimming || self.saving() {
            self.still_saving();
            return false;
        }
        let deleting = Arc::strong_count(&self.uploads.borrow().deleting) > 1;
        let uploading = self.uploading();
        if !uploading && !deleting {
            return true;
        }
        self.shell.cancel();
        if !uploading {
            return self.shell.ask(&Question {
                title: "Links are still being deleted.".into(),
                details: "They may still work if you quit now.".into(),
                act: "Quit Anyway",
                more: None,
                leave: "Stay",
                careful: true,
            });
        }
        self.shell.ask(&Question {
            title: "An upload is still in progress.".into(),
            details: "The file may already be online if you quit now.".into(),
            act: "Quit Anyway",
            more: None,
            leave: "Stay",
            careful: true,
        })
    }
}
