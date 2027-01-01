use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::history::Meta;

pub mod account;
pub mod flow;
pub mod server;
pub(crate) mod service;
#[cfg(unix)]
pub mod sign_in;
#[cfg(test)]
mod tests;
pub mod ways;

use service::{Client, Code, Remote};
use ways::Ways;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    /// Of the person, from the server; an email address can change.
    #[serde(rename = "accountId")]
    pub account: String,
    /// Of the server it is on, whose address can change too.
    #[serde(rename = "serverKey")]
    pub server: String,
    pub public_id: String,
    pub url: String,
    pub output_rev: u64,
    pub expires_at: u64,
}

impl Upload {
    /// The server can change the address and the end of a link.
    pub(crate) fn is(&self, other: &Self) -> bool {
        self.public_id == other.public_id
            && self.account == other.account
            && self.server == other.server
    }
}

/// Of one sign-in; `false` once that has ended.
pub(crate) type Live = Arc<AtomicBool>;

#[derive(Clone)]
pub struct Credentials {
    pub account: String,
    pub origin: String,
    /// Its key.
    pub server: String,
    pub ways: Arc<Ways>,
    pub token: String,
    /// Ends with the sign-in, and every job begun with it too.
    pub live: Live,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub output: PathBuf,
    pub output_rev: u64,
    pub account: String,
}

pub struct Request {
    pub target: Target,
    /// The earliest date known of it, epoch ms.
    pub captured_at: u64,
    pub expires_in_days: Option<u16>,
}

pub enum Order {
    SignIn(Option<Credentials>),
    /// Signs out, on the server too.
    Disconnect,
    Upload(Request),
    Cancel(Target),
    /// Answered with those that may still be online, and why.
    Delete(Vec<Upload>, Deleted),
}

pub type Deleted = Box<dyn FnOnce(Vec<Upload>, Option<Failure>) + Send>;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Uploading(f64),
    Linked {
        link: Upload,
        /// The count of the clipboard with it; `None`: it is not there.
        receipt: Option<isize>,
    },
    /// The account was refused; with the count of the clipboard when the upload was asked for.
    Refused(Option<isize>),
    Failed(&'static str),
    Said(&'static str),
}

impl Status {
    pub fn text(&self) -> String {
        match self {
            Self::Connecting => "Connect to upload…".into(),
            Self::Uploading(_) => "Uploading…".into(),
            Self::Linked { link, .. } => link.url.clone(),
            Self::Refused(_) => "Access expired or revoked".into(),
            Self::Failed(text) | Self::Said(text) => (*text).into(),
        }
    }
}

/// Of a file on its way up or down, for the Library.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    Waiting,
    /// The part that is done.
    Moving(f64),
    Failed(&'static str),
}

#[derive(Debug)]
pub enum Failure {
    Cancelled,
    StaleOutput,
    SignInRequired,
    OtherAccount,
    SessionChanged,
    Local(io::Error),
    Network,
    /// By the server itself.
    Refused(Code),
    /// Not an answer of the server: it says nothing about the account.
    Foreign(u16),
    InvalidResponse,
    /// What is at the address got nothing, and why.
    Unfit(&'static str),
    /// The person may not keep so much on the server; nothing was sent. In bytes.
    Full {
        used: u64,
        limit: u64,
        needed: u64,
    },
    /// The upload was given up after it was published, and it was not deleted: the user has to know
    /// that the old file may still be online.
    MayBeOnline(Upload),
}

impl Failure {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Unfit(why) => why,
            Self::Refused(Code::UnsupportedVersion) => server::NEWER,
            Self::Refused(Code::DiskFull) => "No space left on the server",
            Self::Foreign(413) => "File is too large for the server",
            Self::Network | Self::Refused(Code::Internal | Code::TimedOut) | Self::Foreign(_) => {
                "Cannot reach the server"
            }
            Self::SignInRequired => "Access expired or was revoked. Connect again.",
            Self::StaleOutput => flow::CHANGED,
            Self::SessionChanged | Self::OtherAccount => "Account changed",
            Self::Full { .. } => "Not enough Cloud storage",
            Self::Local(_) => "Could not read the capture",
            Self::Refused(Code::TooLarge) => "File is too large for the server",
            Self::MayBeOnline(_) => "Old upload may still be online",
            Self::Cancelled => "Upload canceled",
            _ => "Upload failed",
        }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Local(error)
    }
}

#[derive(Debug)]
pub enum Notice {
    LinkReady(Target, Upload),
    Progress(Target, u64, u64),
    Failed(Target, Failure),
}

pub struct Save {
    pub output: PathBuf,
    pub upload: Upload,
}

impl Save {
    /// Run on the history writer against its latest metadata. A stale revision must be refused.
    pub fn apply(self, meta: &mut Meta) -> bool {
        if self.upload.output_rev != meta.rev || self.upload.output_rev != meta.output_rev {
            return false;
        }
        meta.uploads.push(self.upload);
        true
    }
}

/// Runs until the returned sender is dropped. `save` delegates to the history writer: true after a
/// durable save, false on stale output. `poster` makes a JPEG of the first picture of a video; it and
/// `notify` run on the upload thread.
pub fn start(
    save: impl FnMut(Save) -> io::Result<bool> + Send + 'static,
    poster: impl Fn(&Path) -> Option<Vec<u8>> + Send + 'static,
    notify: impl FnMut(Notice) + Send + 'static,
) -> io::Result<Sender<Order>> {
    let (orders, input) = mpsc::channel();
    thread::Builder::new()
        .name("upload".into())
        .spawn(move || {
            Worker {
                input,
                pending: VecDeque::new(),
                client: None,
                broken: Vec::new(),
                leaving: Vec::new(),
                save,
                poster,
                notify,
            }
            .run();
        })?;
    Ok(orders)
}

fn delete(client: &Client, links: Vec<Upload>) -> (Vec<Upload>, Option<Failure>) {
    let (mut left, mut why) = (Vec::new(), None);
    for link in links {
        // The others would fail as well, each after its timeout.
        if matches!(
            why,
            Some(
                Failure::Network
                    | Failure::Foreign(_)
                    | Failure::SignInRequired
                    | Failure::SessionChanged
                    | Failure::Unfit(_)
                    | Failure::Refused(Code::UnsupportedVersion)
            )
        ) {
            left.push(link);
            continue;
        }
        let failure = if link.account != client.account || link.server != client.server {
            Failure::OtherAccount
        } else {
            match client.over(|client| client.delete(&link.public_id)) {
                Ok(()) => continue,
                Err(failure) => failure,
            }
        };
        left.push(link);
        why = Some(failure);
    }
    (left, why)
}

fn leave(client: Client) {
    thread::spawn(move || {
        if client.begin().is_err() {
            return;
        }
        while let Err(Failure::Network | Failure::Foreign(_)) = client.disconnect() {
            if !client.go_over() {
                break;
            }
        }
    });
}

struct Worker<S, P, N> {
    input: Receiver<Order>,
    pending: VecDeque<Request>,
    client: Option<Rc<Client>>,
    /// Uploads of `client` that broke off: the server keeps their place for an hour.
    broken: Vec<String>,
    /// Disconnected, still to be told to the server.
    leaving: Vec<Rc<Client>>,
    save: S,
    poster: P,
    notify: N,
}

impl<S, P, N> Worker<S, P, N>
where
    S: FnMut(Save) -> io::Result<bool>,
    P: Fn(&Path) -> Option<Vec<u8>>,
    N: FnMut(Notice),
{
    fn run(&mut self) {
        loop {
            match self.input.try_recv() {
                Ok(order) => self.order(order),
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    // Not before: a stopped upload deletes what it sent with the same token.
                    for client in self.leaving.drain(..) {
                        leave(client.again());
                    }
                    if let Some(request) = self.pending.pop_front() {
                        self.process(request);
                    } else if let Ok(order) = self.input.recv() {
                        self.order(order);
                    } else {
                        return;
                    }
                }
            }
        }
    }

    fn order(&mut self, order: Order) {
        match order {
            Order::SignIn(credentials) => {
                self.broken.clear();
                self.client = credentials.map(|credentials| Rc::new(Client::new(credentials)));
                if let Some(client) = &self.client {
                    client.refresh(true);
                }
                self.drop_pending();
            }
            Order::Disconnect => {
                self.leaving.extend(self.client.take());
                self.drop_pending();
            }
            Order::Cancel(target) => {
                let notify = &mut self.notify;
                self.pending.retain(|request| {
                    if request.target == target {
                        notify(Notice::Failed(request.target.clone(), Failure::Cancelled));
                        false
                    } else {
                        true
                    }
                });
            }
            // Not behind an upload, which can take minutes.
            Order::Delete(links, done) => match self.client.as_ref().map(|client| client.again()) {
                Some(client) => {
                    thread::spawn(move || {
                        let (left, why) = delete(&client, links);
                        done(left, why);
                    });
                }
                None => done(links, Some(Failure::SignInRequired)),
            },
            Order::Upload(request) => {
                let account = self.client.as_ref().map(|client| &client.account);
                if account != Some(&request.target.account) {
                    let failure = match account {
                        Some(_) => Failure::OtherAccount,
                        None => Failure::SignInRequired,
                    };
                    (self.notify)(Notice::Failed(request.target, failure));
                } else {
                    self.pending.push_back(request);
                }
            }
        }
    }

    fn drop_pending(&mut self) {
        for request in self.pending.drain(..) {
            (self.notify)(Notice::Failed(request.target, Failure::SessionChanged));
        }
    }

    fn checkpoint(&mut self, target: &Target) -> Result<(), Failure> {
        let mut result = Ok(());
        loop {
            match self.input.try_recv() {
                Ok(order) => {
                    match &order {
                        Order::SignIn(_) | Order::Disconnect => {
                            result = Err(Failure::SessionChanged);
                        }
                        Order::Cancel(cancelled) if cancelled == target && result.is_ok() => {
                            result = Err(Failure::Cancelled);
                        }
                        _ => {}
                    }
                    self.order(order);
                }
                Err(TryRecvError::Empty) => return result,
                Err(TryRecvError::Disconnected) => return Err(Failure::SessionChanged),
            }
        }
    }

    fn process(&mut self, request: Request) {
        let notice = match self.upload(&request) {
            Ok(upload) => Notice::LinkReady(request.target, upload),
            Err(error) => {
                let error = if matches!(
                    error,
                    Failure::Refused(Code::Unauthorized) | Failure::SignInRequired
                ) {
                    self.client = None;
                    Failure::SignInRequired
                } else {
                    error
                };
                Notice::Failed(request.target, error)
            }
        };
        (self.notify)(notice);
        if let Some(client) = &self.client {
            client.refresh(false);
        }
    }

    fn upload(&mut self, request: &Request) -> Result<Upload, Failure> {
        let target = &request.target;
        // The session can change on the way; a published upload is deleted with the old one.
        let client = self.client.clone().ok_or(Failure::SignInRequired)?;
        let mut file = File::open(&target.output)?;
        let size = file.metadata()?.len();
        client.begin()?;
        // The network of the user can fail for a moment too: that is no block.
        let mut again = client.has_reserve();
        let remote = loop {
            match client.create(request, size) {
                Err(Failure::Network | Failure::Foreign(_)) if again => {
                    again = false;
                    thread::sleep(service::PAUSE);
                    self.checkpoint(target)?;
                }
                Err(Failure::Network | Failure::Foreign(_)) if client.go_over() => {
                    self.checkpoint(target)?;
                }
                Err(Failure::Full { .. }) if !self.broken.is_empty() => {
                    for id in self.broken.drain(..) {
                        let _ = client.delete(&id);
                    }
                }
                created => break created?,
            }
        };
        let mut completing = false;
        let failure = match self.publish(&client, target, &remote, &mut file, size, &mut completing)
        {
            // Saved in the history: from here the upload stays.
            Ok(upload) => {
                return match self.checkpoint(target) {
                    Err(Failure::SessionChanged) => Err(Failure::MayBeOnline(upload)),
                    _ => Ok(upload),
                };
            }
            Err(failure) => failure,
        };
        if matches!(failure, Failure::Refused(Code::Unauthorized)) {
            self.client = None;
        }
        // Nobody waits for another timeout to hear that the server is away, or refuses the token.
        let away = matches!(
            failure,
            Failure::Network | Failure::Foreign(_) | Failure::Refused(Code::Unauthorized)
        );
        if (away && !completing) || client.delete(&remote.public_id).is_err() {
            if completing {
                return Err(Failure::MayBeOnline(Upload {
                    account: target.account.clone(),
                    server: client.server.clone(),
                    public_id: remote.public_id,
                    url: String::new(),
                    output_rev: target.output_rev,
                    expires_at: 0,
                }));
            }
            self.broken.push(remote.public_id);
        }
        Err(failure)
    }

    /// `completing` is set before the request that publishes: its reply can be lost.
    fn publish(
        &mut self,
        client: &Client,
        target: &Target,
        remote: &Remote,
        file: &mut File,
        size: u64,
        completing: &mut bool,
    ) -> Result<Upload, Failure> {
        let published = match self.transfer(client, target, remote, file, size, completing) {
            stopped @ Err(
                Failure::Refused(Code::Unauthorized) | Failure::Cancelled | Failure::SessionChanged,
            ) => stopped,
            outcome => self.checkpoint(target).and(outcome),
        }?;
        let upload = Upload {
            account: target.account.clone(),
            server: client.server.clone(),
            public_id: remote.public_id.clone(),
            url: published.url,
            output_rev: target.output_rev,
            expires_at: published.expires_at,
        };
        let saved = (self.save)(Save {
            output: target.output.clone(),
            upload: upload.clone(),
        })?;
        saved.then_some(upload).ok_or(Failure::StaleOutput)
    }

    fn transfer(
        &mut self,
        client: &Client,
        target: &Target,
        remote: &Remote,
        file: &mut File,
        size: u64,
        completing: &mut bool,
    ) -> Result<service::Published, Failure> {
        const RECONNECTS: u8 = 3;
        // The 16 MiB the server takes would not get through a slow uplink within the request timeout.
        const MAX_CHUNK_BYTES: usize = 4 * 1024 * 1024;
        // Some providers let a connection begin and then swallow it: that shows on a small chunk.
        const FIRST_BYTES: usize = 256 * 1024;
        const SWALLOWED: u64 = 64 * 1024;
        let mut swallowed = 0;
        let mut first = client.has_reserve();
        // The next probe is the first request to another address.
        let mut moved = false;
        let mut offset = 0;
        let mut reconnects = 0;
        let mut probe = false;
        let chunk_bytes = remote.chunk_bytes.min(MAX_CHUNK_BYTES);
        let mut bytes = vec![0; size.min(chunk_bytes as u64) as usize];
        let mut sha256 = None;
        loop {
            self.checkpoint(target)?;
            let (result, limit) = if probe {
                (client.offset(remote), size)
            } else if offset < size {
                let (most, wait) = match first {
                    true => (bytes.len().min(FIRST_BYTES), service::SOON),
                    false => (bytes.len(), service::WAIT),
                };
                let count = (size - offset).min(most as u64) as usize;
                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(&mut bytes[..count])?;
                (
                    client.chunk(remote, offset, &bytes[..count], wait),
                    offset + count as u64,
                )
            } else {
                if sha256.is_none() {
                    file.rewind()?;
                    let mut hash = Sha256::new();
                    io::copy(file, &mut hash)?;
                    sha256 = Some(format!("{:x}", hash.finalize()));
                    if target.output.extension().is_some_and(|ext| ext == "mp4")
                        && let Some(jpeg) = (self.poster)(&target.output)
                    {
                        // The link is good without it.
                        let _ = client.poster(remote, &jpeg);
                    }
                    self.checkpoint(target)?;
                }
                *completing = true;
                match client.complete(remote, sha256.as_deref().unwrap()) {
                    Ok(published) => return Ok(published),
                    Err(error) => (Err(error), size),
                }
            };
            match result {
                Ok(next) if next <= limit && (probe || next > offset) => {
                    if next > offset {
                        reconnects = 0;
                        (self.notify)(Notice::Progress(target.clone(), next, size));
                    }
                    let short = client.has_reserve()
                        && probe
                        && !moved
                        && next < size
                        && next < offset + SWALLOWED;
                    swallowed = if short { swallowed + 1 } else { 0 };
                    offset = next;
                    probe = swallowed == 2;
                    if probe && !client.go_over() {
                        return Err(Failure::Network);
                    }
                    first = short || moved;
                    moved = probe;
                }
                Ok(_) => return Err(Failure::InvalidResponse),
                Err(Failure::Network) if probe && client.go_over() => {
                    (moved, reconnects) = (true, 0);
                }
                Err(Failure::Foreign(_)) if client.go_over() => {
                    (moved, reconnects, probe) = (true, 0, true);
                }
                Err(Failure::Network) if reconnects < RECONNECTS => {
                    reconnects += 1;
                    probe = true;
                }
                Err(error) => return Err(error),
            }
        }
    }
}
