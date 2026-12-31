//! A drag by the protocol XDND 5.

use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::{CURRENT_TIME, NONE};

use super::server::{Data, Formats, Result, Server};

const VERSION: u32 = 5;
const ESCAPE: Keycode = 9;
/// mutter keeps the release of the button from us when nothing takes the drop, and hides its
/// receiver. When the pointer leaves a window instead, a movement comes with that.
const LEFT: Duration = Duration::from_millis(300);
/// The same over the desktop, where there is no receiver to hide: only a pointer at rest.
const REST: Duration = Duration::from_secs(2);
const ANSWER: Duration = Duration::from_secs(2);
const FETCH: Duration = Duration::from_secs(10);

pub struct Drag {
    pub formats: Vec<(Atom, Data)>,
    /// The drag ends then without a drop.
    pub deadline: Option<Instant>,
    taken: Sender<bool>,
    stage: Stage,
    /// The windows of the compositor have ids of this client.
    compositor: Option<u32>,
    /// It stands for all windows of Wayland, and may lie elsewhere than they do: mutter forgets the
    /// scale.
    receiver: Option<Window>,
    target: Option<Window>,
    accepted: bool,
    /// Its answer to the last position is not here yet.
    asked: bool,
    moved: bool,
    at: (i16, i16),
    time: Timestamp,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Held,
    Released,
    Dropped,
}

impl Server {
    pub fn drag(&mut self, formats: Formats, taken: Sender<bool>) -> Result<()> {
        self.end(false)?;
        let formats = self.intern(formats)?;
        let compositor = self
            .property(self.root, self.atoms._NET_SUPPORTING_WM_CHECK)?
            .map(|window| self.client(window));
        self.grab()?;
        let pointer = self.conn.query_pointer(self.root)?.reply()?;
        // Before the compositor hears of the drag and shows its receiver.
        self.watch(EventMask::SUBSTRUCTURE_NOTIFY)?;
        self.conn
            .set_selection_owner(self.window, self.atoms.XdndSelection, CURRENT_TIME)?;
        self.drag = Some(Drag {
            formats,
            deadline: None,
            taken,
            stage: Stage::Held,
            compositor,
            receiver: None,
            target: None,
            accepted: false,
            asked: false,
            moved: true,
            at: (pointer.root_x, pointer.root_y),
            time: CURRENT_TIME,
        });
        if !pointer.mask.contains(KeyButMask::BUTTON1) {
            self.end(false)?;
        }
        Ok(())
    }

    fn grab(&self) -> Result<()> {
        let font = self.conn.generate_id().map_err(std::io::Error::other)?;
        let cursor = self.conn.generate_id().map_err(std::io::Error::other)?;
        self.conn.open_font(font, b"cursor")?;
        // `XC_hand2` and its mask.
        self.conn
            .create_glyph_cursor(cursor, font, font, 60, 61, 0, 0, 0, !0, !0, !0)?;
        let events = EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        let mode = GrabMode::ASYNC;
        let mut status = GrabStatus::ALREADY_GRABBED;
        // The connection of the windows lets it go, and may be later than this one.
        for _ in 0..20 {
            status = self
                .conn
                .grab_pointer(
                    false,
                    self.root,
                    events,
                    mode,
                    mode,
                    NONE,
                    cursor,
                    CURRENT_TIME,
                )?
                .reply()?
                .status;
            if status == GrabStatus::SUCCESS {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.conn.free_cursor(cursor)?;
        self.conn.close_font(font)?;
        if status != GrabStatus::SUCCESS {
            return Err(std::io::Error::other("the pointer is taken").into());
        }
        self.conn
            .grab_keyboard(false, self.root, CURRENT_TIME, mode, mode)?
            .reply()?;
        Ok(())
    }

    pub fn dragged(&mut self, event: &Event) -> Result<()> {
        let of = |window| window & !self.conn.setup().resource_id_mask;
        let Some(drag) = &mut self.drag else {
            return Ok(());
        };
        match event {
            Event::MotionNotify(event) if drag.stage == Stage::Held => {
                drag.at = (event.root_x, event.root_y);
                drag.time = event.time;
                drag.moved = true;
                drag.deadline = None;
            }
            Event::ButtonRelease(event) if event.detail == 1 && drag.stage == Stage::Held => {
                drag.stage = Stage::Released;
                drag.time = event.time;
                // Asked once more: a target may have changed its mind since its last answer.
                drag.moved = true;
                drag.deadline = Some(Instant::now() + ANSWER);
            }
            Event::KeyPress(event) if event.detail == ESCAPE && drag.stage != Stage::Dropped => {
                self.end(false)?;
            }
            Event::MapNotify(event) if drag.compositor == Some(of(event.window)) => {
                if self.property(event.window, self.atoms.XdndAware)?.is_some()
                    && let Some(drag) = &mut self.drag
                {
                    drag.receiver = Some(event.window);
                    drag.moved = true;
                    // KWin hides one receiver and shows another between two windows.
                    if drag.stage == Stage::Held {
                        drag.deadline = None;
                    }
                }
            }
            Event::UnmapNotify(event) if drag.receiver == Some(event.window) => {
                drag.receiver = None;
                if drag.stage == Stage::Held {
                    drag.deadline = Some(Instant::now() + LEFT);
                }
            }
            Event::ClientMessage(event) if event.format == 32 => {
                let [from, flags, ..] = event.data.as_data32();
                if event.type_ == self.atoms.XdndStatus && drag.target == Some(from) {
                    drag.asked = false;
                    drag.accepted = flags & 1 != 0;
                } else if event.type_ == self.atoms.XdndFinished && drag.stage == Stage::Dropped {
                    self.end(flags & 1 != 0)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `false`: nothing to do until the next event or the deadline.
    pub fn steer(&mut self) -> Result<bool> {
        let Some(drag) = &self.drag else {
            return Ok(false);
        };
        if drag.deadline.is_some_and(|end| Instant::now() >= end) {
            self.end(false)?;
            return Ok(true);
        }
        if drag.stage == Stage::Dropped || drag.asked {
            return Ok(false);
        }
        if drag.moved {
            self.ask()?;
            return Ok(true);
        }
        if drag.stage == Stage::Held {
            return Ok(false);
        }
        if let Some(target) = drag.target.filter(|_| drag.accepted) {
            self.send(target, self.atoms.XdndDrop, [0, drag.time, 0, 0])?;
            self.let_go()?;
            if let Some(drag) = &mut self.drag {
                drag.stage = Stage::Dropped;
                drag.deadline = Some(Instant::now() + FETCH);
            }
        } else {
            self.end(false)?;
        }
        Ok(true)
    }

    /// The window under the pointer, whether it takes the files.
    fn ask(&mut self) -> Result<()> {
        let Some(drag) = &self.drag else {
            return Ok(());
        };
        let (at, time, before) = (drag.at, drag.time, drag.target);
        let kinds: Vec<_> = drag.formats.iter().map(|(kind, _)| *kind).collect();
        let target = match drag.receiver {
            Some(receiver) => Some(receiver),
            None => self.under(at)?,
        };
        if target != before {
            if let Some(before) = before {
                self.send(before, self.atoms.XdndLeave, [0; 4])?;
            }
            if let Some(target) = target {
                let kind = |at| kinds.get(at).copied().unwrap_or(NONE);
                let about = [VERSION << 24, kind(0), kind(1), kind(2)];
                self.send(target, self.atoms.XdndEnter, about)?;
            }
        }
        if let Some(target) = target {
            let at = (at.0 as u16 as u32) << 16 | at.1 as u16 as u32;
            let about = [0, at, time, self.atoms.XdndActionCopy];
            self.send(target, self.atoms.XdndPosition, about)?;
        }
        if let Some(drag) = &mut self.drag {
            drag.moved = false;
            drag.asked = target.is_some();
            drag.accepted &= target == before;
            drag.target = target;
            // Only a compositor takes the button away.
            if drag.stage == Stage::Held && target.is_none() && drag.compositor.is_some() {
                drag.deadline = Some(Instant::now() + REST);
            }
        }
        Ok(())
    }

    fn under(&self, (x, y): (i16, i16)) -> Result<Option<Window>> {
        let mut window = self.root;
        loop {
            let at = self.conn.translate_coordinates(self.root, window, x, y)?;
            // Gone since the last step.
            let Ok(at) = at.reply() else {
                return Ok(None);
            };
            if at.child == NONE {
                return Ok(None);
            }
            window = at.child;
            if self.property(window, self.atoms.XdndAware)?.is_some() {
                return Ok(Some(window));
            }
        }
    }

    fn end(&mut self, taken: bool) -> Result<()> {
        let Some(drag) = self.drag.take() else {
            return Ok(());
        };
        if let Some(target) = drag.target.filter(|_| drag.stage != Stage::Dropped) {
            self.send(target, self.atoms.XdndLeave, [0; 4])?;
        }
        self.let_go()?;
        self.watch(EventMask::NO_EVENT)?;
        self.conn
            .set_selection_owner(NONE, self.atoms.XdndSelection, CURRENT_TIME)?;
        let _ = drag.taken.send(taken);
        Ok(())
    }

    fn let_go(&self) -> Result<()> {
        self.conn.ungrab_pointer(CURRENT_TIME)?;
        self.conn.ungrab_keyboard(CURRENT_TIME)?;
        Ok(())
    }

    fn watch(&self, events: EventMask) -> Result<()> {
        let events = ChangeWindowAttributesAux::new().event_mask(events);
        self.conn.change_window_attributes(self.root, &events)?;
        Ok(())
    }

    fn send(&self, to: Window, kind: Atom, [a, b, c, d]: [u32; 4]) -> Result<()> {
        let message = ClientMessageEvent::new(32, to, kind, [self.window, a, b, c, d]);
        self.conn
            .send_event(false, to, EventMask::NO_EVENT, message)?;
        Ok(())
    }

    /// Its first number.
    fn property(&self, window: Window, name: Atom) -> Result<Option<u32>> {
        let property = self
            .conn
            .get_property(false, window, name, AtomEnum::ANY, 0, 1)?;
        let value = property.reply().ok();
        Ok(value.and_then(|value| value.value32()?.next()))
    }

    fn client(&self, window: Window) -> u32 {
        window & !self.conn.setup().resource_id_mask
    }
}
