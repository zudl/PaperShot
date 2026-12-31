//! Owns the selections, on a connection and a thread of its own: others paste while the main thread
//! works.

use std::collections::VecDeque;
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::errors::ReplyError;
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

use super::drag::Drag;
use super::transfer;

pub type Result<T> = std::result::Result<T, ReplyError>;
pub type Formats = Vec<(&'static str, Data)>;
type Order = Box<dyn FnOnce(&mut Server) + Send>;

/// More goes in parts of this size.
const PART: usize = 1 << 20;

#[derive(Clone)]
pub enum Data {
    Bytes(Arc<Vec<u8>>),
    /// Read when it is asked for.
    File(PathBuf),
    /// The key of a transfer, made when it is asked for: one key serves one reader.
    Transfer(Vec<PathBuf>),
}

impl<T: Into<Vec<u8>>> From<T> for Data {
    fn from(bytes: T) -> Self {
        Self::Bytes(Arc::new(bytes.into()))
    }
}

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        CLIPBOARD,
        INCR,
        TARGETS,
        TIMESTAMP,
        WAKE: b"_PAPERSHOT_WAKE",
        XdndActionCopy,
        XdndAware,
        XdndDrop,
        XdndEnter,
        XdndFinished,
        XdndLeave,
        XdndPosition,
        XdndSelection,
        XdndStatus,
        _NET_SUPPORTING_WM_CHECK,
    }
}

pub struct Server {
    pub conn: Arc<RustConnection>,
    pub root: Window,
    pub window: Window,
    pub atoms: Atoms,
    pub drag: Option<Drag>,
    count: isize,
    since: Timestamp,
    copied: Vec<(Atom, Data)>,
    sending: VecDeque<Part>,
    orders: Receiver<Order>,
}

/// The rest of something large.
struct Part {
    to: Window,
    property: Atom,
    kind: Atom,
    bytes: Arc<Vec<u8>>,
    sent: usize,
}

struct Remote {
    conn: Arc<RustConnection>,
    window: Window,
    wake: Atom,
    orders: Sender<Order>,
}

/// Runs `act` on the thread of the selections, and waits for it.
pub fn order<T: Send + 'static>(
    act: impl FnOnce(&mut Server) -> Result<T> + Send + 'static,
) -> io::Result<T> {
    static REMOTE: OnceLock<std::result::Result<Remote, String>> = OnceLock::new();
    let remote = REMOTE
        .get_or_init(|| start().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| io::Error::other(error.clone()))?;
    let (sender, answer) = channel();
    let gone = || io::Error::other("the X server is gone");
    let order: Order = Box::new(move |server| {
        let _ = sender.send(act(server));
    });
    remote.orders.send(order).map_err(|_| gone())?;
    let wake = ClientMessageEvent::new(32, remote.window, remote.wake, [0; 5]);
    remote
        .conn
        .send_event(false, remote.window, EventMask::NO_EVENT, wake)
        .and_then(|_| remote.conn.flush())
        .map_err(io::Error::other)?;
    answer.recv().map_err(|_| gone())?.map_err(io::Error::other)
}

fn start() -> std::result::Result<Remote, Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let atoms = Atoms::new(&conn)?.reply()?;
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root,
        -1,
        -1,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().override_redirect(1),
    )?;
    conn.xfixes_query_version(5, 0)?.reply()?;
    let owners = SelectionEventMask::SET_SELECTION_OWNER
        | SelectionEventMask::SELECTION_WINDOW_DESTROY
        | SelectionEventMask::SELECTION_CLIENT_CLOSE;
    conn.xfixes_select_selection_input(window, atoms.CLIPBOARD, owners)?;
    conn.sync()?;

    let conn = Arc::new(conn);
    let (sender, orders) = channel();
    let mut server = Server {
        conn: conn.clone(),
        root,
        window,
        atoms,
        drag: None,
        count: 0,
        since: CURRENT_TIME,
        copied: Vec::new(),
        sending: VecDeque::new(),
        orders,
    };
    std::thread::Builder::new()
        .name("exchange".into())
        .spawn(move || {
            if let Err(error) = server.run() {
                eprintln!("the clipboard: {error}");
            }
        })?;
    Ok(Remote {
        conn,
        window,
        wake: atoms.WAKE,
        orders: sender,
    })
}

impl Server {
    fn run(&mut self) -> Result<()> {
        loop {
            self.conn.flush()?;
            if let Some(event) = self.conn.poll_for_event()? {
                self.take(event)?;
            } else if let Ok(order) = self.orders.try_recv() {
                order(self);
            } else if !self.steer()? {
                self.wait(self.drag.as_ref().and_then(|drag| drag.deadline))?;
            }
        }
    }

    fn wait(&self, until: Option<Instant>) -> io::Result<()> {
        let mut ready = libc::pollfd {
            fd: self.conn.stream().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let limit = until.map_or(-1, |until| {
            until.saturating_duration_since(Instant::now()).as_millis() as i32 + 1
        });
        if unsafe { libc::poll(&raw mut ready, 1, limit) } >= 0 {
            return Ok(());
        }
        match io::Error::last_os_error() {
            error if error.kind() == io::ErrorKind::Interrupted => Ok(()),
            error => Err(error),
        }
    }

    fn take(&mut self, event: Event) -> Result<()> {
        match event {
            Event::XfixesSelectionNotify(event) => {
                self.count += 1;
                self.since = event.selection_timestamp;
                if event.owner != self.window {
                    self.copied.clear();
                }
            }
            Event::SelectionRequest(event) => self.give(&event)?,
            Event::PropertyNotify(event) if event.state == Property::DELETE => {
                self.send_part(event.window, event.atom)?;
            }
            Event::DestroyNotify(event) => self.sending.retain(|part| part.to != event.window),
            event => self.dragged(&event)?,
        }
        Ok(())
    }

    /// Of every owner until now, those of other programs too.
    pub fn count(&mut self) -> Result<isize> {
        self.conn.sync()?;
        while let Some(event) = self.conn.poll_for_event()? {
            self.take(event)?;
        }
        Ok(self.count)
    }

    /// `None`: something newer than `at` is there.
    pub fn publish(&mut self, at: Option<isize>, formats: Formats) -> Result<Option<isize>> {
        let now = self.count()?;
        if at.is_some_and(|at| at != now) {
            return Ok(None);
        }
        self.copied = self.intern(formats)?;
        let clipboard = self.atoms.CLIPBOARD;
        self.conn
            .set_selection_owner(self.window, clipboard, CURRENT_TIME)?;
        let count = self.count()?;
        let owner = self.conn.get_selection_owner(clipboard)?.reply()?.owner;
        Ok((owner == self.window).then_some(count))
    }

    pub fn intern(&self, formats: Formats) -> Result<Vec<(Atom, Data)>> {
        let atom = |(name, data): (&str, Data)| {
            let atom = self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom;
            Ok((atom, data))
        };
        formats.into_iter().map(atom).collect()
    }

    fn give(&mut self, event: &SelectionRequestEvent) -> Result<()> {
        // Clients of old conventions name no property.
        let property = match event.property {
            NONE => event.target,
            property => property,
        };
        let given = self.answer(event, property)?;
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: event.time,
            requestor: event.requestor,
            selection: event.selection,
            target: event.target,
            property: if given { property } else { NONE },
        };
        self.conn
            .send_event(false, event.requestor, EventMask::NO_EVENT, notify)?;
        Ok(())
    }

    fn answer(&mut self, event: &SelectionRequestEvent, property: Atom) -> Result<bool> {
        let (to, target) = (event.requestor, event.target);
        let formats = if event.selection == self.atoms.XdndSelection {
            self.drag.as_ref().map(|drag| &drag.formats)
        } else {
            Some(&self.copied)
        };
        let Some(formats) = formats else {
            return Ok(false);
        };
        let replace = PropMode::REPLACE;
        if target == self.atoms.TARGETS {
            let mut kinds = vec![self.atoms.TARGETS, self.atoms.TIMESTAMP];
            kinds.extend(formats.iter().map(|(kind, _)| *kind));
            self.conn
                .change_property32(replace, to, property, AtomEnum::ATOM, &kinds)?;
            return Ok(true);
        }
        if target == self.atoms.TIMESTAMP {
            let since = [self.since];
            self.conn
                .change_property32(replace, to, property, AtomEnum::INTEGER, &since)?;
            return Ok(true);
        }
        let bytes = match formats.iter().find(|(kind, _)| *kind == target) {
            Some((_, Data::Bytes(bytes))) => bytes.clone(),
            Some((_, Data::File(path))) => match std::fs::read(path) {
                Ok(bytes) => Arc::new(bytes),
                Err(_) => return Ok(false),
            },
            Some((_, Data::Transfer(files))) => match transfer::start(files) {
                Ok(key) => Arc::new(key),
                Err(error) => {
                    eprintln!("no transfer of files: {error}");
                    return Ok(false);
                }
            },
            None => return Ok(false),
        };
        if bytes.len() <= PART.min(self.conn.maximum_request_bytes() / 2) {
            self.conn
                .change_property8(replace, to, property, target, &bytes)?;
            return Ok(true);
        }
        let events = EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY;
        self.conn
            .change_window_attributes(to, &ChangeWindowAttributesAux::new().event_mask(events))?;
        let size = [bytes.len() as u32];
        self.conn
            .change_property32(replace, to, property, self.atoms.INCR, &size)?;
        self.sending.push_back(Part {
            to,
            property,
            kind: target,
            bytes,
            sent: 0,
        });
        Ok(true)
    }

    /// The reader has deleted the part before. An empty one is the end.
    fn send_part(&mut self, to: Window, property: Atom) -> Result<()> {
        let of = |part: &Part| part.to == to && part.property == property;
        let Some(at) = self.sending.iter().position(of) else {
            return Ok(());
        };
        let part = &mut self.sending[at];
        let size = PART.min(self.conn.maximum_request_bytes() / 2);
        let end = part.bytes.len().min(part.sent + size);
        let bytes = &part.bytes[part.sent..end];
        self.conn
            .change_property8(PropMode::REPLACE, to, property, part.kind, bytes)?;
        let last = bytes.is_empty();
        part.sent = end;
        if last {
            self.sending.remove(at);
        }
        Ok(())
    }
}
