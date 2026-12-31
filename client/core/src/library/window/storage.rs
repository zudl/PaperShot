//! Storage & Clean Up: what takes the space, and what can go. Nothing goes without a list of it.

use std::collections::BTreeSet;

use super::*;
use crate::library::size_text;

const WIDTH: f64 = 500.0;
const PAD: f64 = 22.0;
/// Of a line in the list.
const LINE: f64 = 54.0;
const MONTH: u64 = 30 * DAY;

/// What is offered, with what it is.
const OFFERS: [(&str, &str); 4] = [
    (
        "Already in cloud",
        "The same file stays in the cloud until its link ends.",
    ),
    ("Largest recordings", "Choose what can go."),
    ("No live links, over 30 days old", "Choose what can go."),
    (
        "Due within 7 days",
        "They go by themselves then. Keep Here in the Library makes them stay.",
    ),
];
const IN_CLOUD: usize = 0;

pub(super) struct Storage {
    area: Rect,
    /// The list that is open; `None`: the first page.
    offer: Option<usize>,
    ticked: BTreeSet<u64>,
    scroll: Scroll,
    close: Button,
    settings: Button,
    offers: [Button; OFFERS.len()],
    back: Button,
    remove: Button,
}

impl Storage {
    fn new() -> Self {
        let button = |face: fn(String) -> Face, text: &str| Button::new(face(text.into()));
        Self {
            area: Rect::default(),
            offer: None,
            ticked: BTreeSet::new(),
            scroll: Scroll::default(),
            close: button(Face::Quiet, "✕"),
            settings: button(Face::Plain, "Change…"),
            offers: OFFERS.map(|_| button(Face::Plain, "Review…")),
            back: button(Face::Plain, "Back"),
            remove: button(Face::Primary, ""),
        }
    }

    fn list(&self, theme: &Theme) -> Rect {
        let px = |n| theme.px(n);
        Rect {
            x: self.area.x + px(PAD),
            y: self.area.y + px(74.0),
            width: self.area.width - px(2.0 * PAD),
            height: (self.area.height - px(74.0 + 80.0)).max(0.0),
        }
    }
}

impl Library {
    pub(in crate::library) fn open_storage(&mut self) {
        self.storage = Some(Storage::new());
        self.update_storage();
    }

    #[cfg(test)]
    pub fn offer_at(&self, offer: usize) -> Point {
        let rect = self.storage.as_ref().unwrap().offers[offer].control.rect;
        Point::new(rect.x + 1.0, rect.y + 1.0)
    }

    #[cfg(test)]
    pub fn remove_at(&self) -> Point {
        let rect = self.storage.as_ref().unwrap().remove.control.rect;
        Point::new(rect.x + 1.0, rect.y + 1.0)
    }

    /// Captures here that `offer` is about.
    fn offered(&self, offer: usize) -> Vec<&Entry> {
        let now = now();
        let is_due = |entry: &Entry| {
            let due = entry.due.as_ref();
            due.is_some_and(|(at, _)| *at <= now + SOON)
        };
        let fits = |entry: &&Entry| {
            entry.is_here()
                && entry.file.is_some()
                && !entry.kept
                && !self.is_moving(entry)
                && match offer {
                    IN_CLOUD => self.is_online() && entry.safe && entry.older.is_empty(),
                    1 => entry.kind != Kind::Screenshot,
                    2 => entry.links().next().is_none() && entry.at.saturating_add(MONTH) < now,
                    _ => is_due(entry),
                }
        };
        let mut all: Vec<_> = self.all.iter().filter(fits).collect();
        all.sort_by_key(|entry| std::cmp::Reverse(entry.bytes + entry.undo));
        all
    }

    /// The chosen ones of the open list.
    fn going(&self) -> Vec<&Entry> {
        let Some((storage, offer)) = self.storage.as_ref().and_then(|s| Some((s, s.offer?))) else {
            return Vec::new();
        };
        let mut all = self.offered(offer);
        all.retain(|entry| {
            let id = entry.revision().map(|revision| revision.item);
            id.is_some_and(|id| storage.ticked.contains(&id))
        });
        all
    }

    /// The lines in sight.
    pub(super) fn listed(&self) -> Vec<&Entry> {
        let Some((storage, offer)) = self.storage.as_ref().and_then(|s| Some((s, s.offer?))) else {
            return Vec::new();
        };
        let height = self.theme.px(LINE);
        let first = (storage.scroll.offset() / height) as usize;
        let count = (storage.list(&self.theme).height / height) as usize + 2;
        let all = self.offered(offer).into_iter();
        all.skip(first).take(count).collect()
    }

    pub(super) fn update_storage(&mut self) {
        if self.storage.is_none() {
            return;
        }
        let theme = self.theme;
        let px = |n| theme.px(n);
        let bounds = self.bounds;
        let counts: Vec<_> = (0..OFFERS.len())
            .map(|offer| self.offered(offer).len())
            .collect();
        let going = self.going().len();
        let Some(storage) = &mut self.storage else {
            return;
        };
        let height = px(456.0).min(bounds.height - px(20.0));
        let width = px(WIDTH).min(bounds.width - px(40.0));
        let (x, y) = ((bounds.width - width) / 2.0, (bounds.height - height) / 2.0);
        let area = Rect::new(x.round(), y.round(), width, height);
        storage.area = area;
        let right = area.right() - px(PAD);
        let side = |y: f64, width: f64| Rect::new(right - px(width), y, px(width), px(26.0));
        storage.close.control.rect = side(area.y + px(12.0), 26.0);
        let first = storage.offer.is_none();
        let there = |rect: Rect, on: bool| if on { rect } else { Rect::default() };
        storage.settings.control.rect = there(side(area.y + px(202.0), 84.0), first);
        for (index, (button, count)) in storage.offers.iter_mut().zip(&counts).enumerate() {
            let y = area.y + px(272.0 + 40.0 * index as f64);
            button.control.rect = there(side(y, 84.0), first);
            button.control.enabled = *count > 0;
        }
        let foot = area.bottom() - px(42.0);
        let back = Rect::new(area.x + px(PAD), foot, px(70.0), px(28.0));
        storage.back.control.rect = there(back, !first);
        let remove = Rect::new(right - px(130.0), foot, px(130.0), px(28.0));
        storage.remove.control.rect = there(remove, !first);
        storage.remove.control.enabled = going > 0;
        storage.remove.face = Face::Primary(match going {
            0 => "Remove Here…".into(),
            count => format!("Remove {count} Here…"),
        });
        let content = storage
            .offer
            .map_or(0.0, |offer| counts[offer] as f64 * px(LINE));
        let view = storage.list(&theme).height;
        storage.scroll.set(storage.scroll.offset(), content, view);
    }

    pub(super) fn storage_event(&mut self, event: &Event, out: &mut Vec<Effect<Command>>) {
        let theme = self.theme;
        let Some(storage) = &mut self.storage else {
            return;
        };
        let mut leaves = storage.close.event(event, out);
        let back = storage.back.event(event, out);
        let remove = storage.remove.event(event, out);
        if storage.settings.event(event, out) {
            out.push(Effect::Command(Command::Settings));
        }
        let mut opened = None;
        for (index, button) in storage.offers.iter_mut().enumerate() {
            if button.event(event, out) {
                opened = Some(index);
            }
        }
        let list = storage.list(&theme);
        let mut pressed = None;
        match *event {
            Event::KeyDown {
                key: Pressed::Escape,
                repeat: false,
                ..
            } => leaves = true,
            Event::PointerDown {
                at,
                button: PointerButton::Primary,
                ..
            } => {
                leaves |= !storage.area.contains(at);
                if storage.offer.is_some() && list.contains(at) {
                    let y = at.y - list.y + storage.scroll.offset();
                    pressed = Some((y / theme.px(LINE)) as usize);
                }
            }
            Event::Scroll { at, delta, .. } if list.contains(at) => {
                let offset = storage.scroll.offset() - delta.y;
                storage.scroll.set(offset, f64::MAX, list.height);
            }
            Event::PointerMove { .. } => return,
            _ => {}
        }
        if leaves {
            self.storage = None;
        } else if back {
            storage.offer = None;
        } else if let Some(offer) = opened {
            storage.offer = Some(offer);
            storage.scroll = Scroll::default();
            // Only what is not lost is chosen before anybody looked.
            let ids = self
                .offered(offer)
                .into_iter()
                .filter(|_| offer == IN_CLOUD);
            let ids = ids
                .filter_map(|entry| Some(entry.revision()?.item))
                .collect();
            self.storage.as_mut().unwrap().ticked = ids;
        } else if let Some((line, offer)) = pressed.zip(storage.offer) {
            let entry = self.offered(offer).get(line).copied();
            let id = entry.and_then(|entry| Some(entry.revision()?.item));
            let ticked = &mut self.storage.as_mut().unwrap().ticked;
            if let Some(id) = id.filter(|id| !ticked.remove(id)) {
                ticked.insert(id);
            }
        } else if remove {
            let going = self.going();
            let bytes = |safe: bool| {
                let fitting = going.iter().filter(|entry| entry.safe == safe);
                fitting.map(|entry| entry.bytes + entry.undo).sum()
            };
            let revisions = |safe: bool| {
                let fitting = going.iter().filter(|entry| entry.safe == safe);
                fitting.filter_map(|entry| entry.revision()).collect()
            };
            out.push(Effect::Command(Command::CleanUp(CleanUp {
                safe: revisions(true),
                only: revisions(false),
                ending: going.iter().filter(|one| one.same && !one.safe).count(),
                frees: [bytes(true), bytes(false)],
            })));
        }
        self.update_storage();
        self.request(out);
        out.push(Effect::Redraw(self.bounds));
    }

    pub(super) fn paint_storage(&self, canvas: &mut dyn Canvas, storage: &Storage) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        canvas.fill(&Path::rect(self.bounds), Color::BLACK.with_alpha(110));
        theme.float(canvas, storage.area);
        let title = match storage.offer {
            Some(offer) => OFFERS[offer].0,
            None => "Storage & Clean Up",
        };
        let left = storage.area.x + px(PAD);
        theme.text(canvas, title, left, storage.area.y + px(25.0), theme.text);
        match storage.offer {
            Some(offer) => self.paint_offer(canvas, storage, offer),
            None => self.paint_space(canvas, storage),
        }
        storage.close.paint(canvas, theme);
    }

    fn paint_space(&self, canvas: &mut dyn Canvas, storage: &Storage) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        let (left, right) = (storage.area.x + px(PAD), storage.area.right() - px(PAD));
        let top = storage.area.y;
        let sum = |fit: &dyn Fn(&Entry) -> u64| self.all.iter().map(fit).sum::<u64>();
        let of = |shot: bool, cloud: bool| {
            sum(&|entry| {
                let is_kind = (entry.kind == Kind::Screenshot) == shot;
                let is_there = if cloud {
                    entry.link.is_some()
                } else {
                    entry.is_here()
                };
                if is_kind && is_there { entry.bytes } else { 0 }
            })
        };
        let undo = sum(&|entry| entry.undo);
        let here = [of(true, false), of(false, false), undo];
        let total = here.iter().sum();
        self.paint_use(
            canvas,
            ("This computer", &size_text(total)),
            &here,
            total,
            Rect::new(left, top + px(68.0), right - left, px(8.0)),
        );
        if self.is_connected() {
            let cloud = [of(true, true), of(false, true)];
            // Files of earlier versions and uploads under way are in the total too.
            let rest = self.space.used.saturating_sub(cloud.iter().sum());
            let parts = [cloud[0], cloud[1], 0, rest];
            let used = space_text(self.space);
            let whole = self.space.limit.unwrap_or(self.space.used);
            let bar = Rect::new(left, top + px(134.0), right - left, px(8.0));
            self.paint_use(canvas, ("Cloud", &used), &parts, whole, bar);
        }
        let line = |canvas: &mut dyn Canvas, y: f64, text: &str, color| {
            theme.text(canvas, text, left, top + px(y), color);
        };
        let days = self.all.iter().find_map(|entry| {
            let (at, _) = entry.due.as_ref()?;
            let id = entry.revision()?.item;
            Some(at.saturating_sub(id) / DAY)
        });
        let clean = match days {
            Some(days) => format!("Automatic clean-up after {days} days"),
            None => "Automatic clean-up".into(),
        };
        let edge = Rect::new(left, top + px(190.0), right - left, px(1.0));
        canvas.fill(&Path::rect(edge), theme.edge());
        line(canvas, 208.0, &clean, theme.text);
        let bin = self.platform.bin();
        let note = format!("An only copy goes to the {bin}.");
        line(canvas, 228.0, &note, theme.secondary);
        line(
            canvas,
            246.0,
            "What is in the cloud too is erased. Kept ones and saved files stay.",
            theme.secondary,
        );
        storage.settings.paint(canvas, theme);
        for (index, ((name, _), button)) in OFFERS.iter().zip(&storage.offers).enumerate() {
            let y = 285.0 + 40.0 * index as f64;
            line(canvas, y, name, theme.text);
            let all = self.offered(index);
            let bytes = all.iter().map(|entry| entry.bytes + entry.undo).sum();
            let text = match all.len() {
                _ if index == IN_CLOUD && !self.is_online() => "Not known offline".into(),
                0 => "Nothing".into(),
                count => format!("{count} · {}", size_text(bytes)),
            };
            let width = theme.measure(canvas, &text).width;
            let x = button.control.rect.x - px(12.0) - width;
            theme.text(canvas, &text, x, top + px(y), theme.secondary);
            button.paint(canvas, theme);
        }
    }

    /// `parts`: screenshots, recordings, originals, others.
    fn paint_use(
        &self,
        canvas: &mut dyn Canvas,
        (name, total): (&str, &str),
        parts: &[u64],
        whole: u64,
        bar: Rect,
    ) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        const NAMES: [&str; 4] = [
            "Screenshots",
            "Recordings",
            "To undo edits",
            "Other versions",
        ];
        let colors = [
            Color::rgb(74, 144, 232),
            Color::rgb(139, 121, 223),
            Color::rgb(229, 168, 78),
            Color::rgb(120, 130, 145),
        ];
        let above = bar.y - px(12.0);
        theme.text(canvas, name, bar.x, above, theme.text);
        let x = bar.right() - theme.measure(canvas, total).width;
        theme.text(canvas, total, x, above, theme.text);
        let shape = Path::rounded_rect(bar, bar.height / 2.0);
        canvas.fill(&shape, theme.edge());
        canvas.save();
        canvas.clip(&shape);
        let (mut x, mut left) = (bar.x, bar.x);
        for ((&part, color), name) in parts.iter().zip(colors).zip(NAMES) {
            if part == 0 {
                continue;
            }
            let width = bar.width * part as f64 / whole.max(1) as f64;
            canvas.fill(&Path::rect(Rect { x, width, ..bar }), color);
            x += width;
            canvas.restore();
            let middle = bar.bottom() + px(14.0);
            let dot = Rect::new(left, middle - px(4.0), px(8.0), px(8.0));
            canvas.fill(&Path::ellipse(dot), color);
            let text = format!("{name} {}", size_text(part));
            theme.text(canvas, &text, left + px(12.0), middle, theme.secondary);
            left += px(26.0) + theme.measure(canvas, &text).width;
            canvas.save();
            canvas.clip(&shape);
        }
        canvas.restore();
    }

    fn paint_offer(&self, canvas: &mut dyn Canvas, storage: &Storage, offer: usize) {
        let theme = &self.theme;
        let px = |n| theme.px(n);
        let list = storage.list(theme);
        let note = OFFERS[offer].1;
        theme.text(
            canvas,
            note,
            list.x,
            storage.area.y + px(50.0),
            theme.secondary,
        );
        let all = self.offered(offer);
        canvas.save();
        canvas.clip(&Path::rect(list));
        for (index, entry) in all.iter().enumerate() {
            let y = list.y + index as f64 * px(LINE) - storage.scroll.offset();
            if y + px(LINE) < list.y || y > list.bottom() {
                continue;
            }
            let Some(revision) = entry.revision() else {
                continue;
            };
            let middle = y + px(LINE) / 2.0;
            let tick = Rect::new(list.x, middle - px(9.0), px(18.0), px(18.0));
            self.paint_tick(canvas, tick, storage.ticked.contains(&revision.item));
            let room = Rect::new(list.x + px(30.0), y + px(5.0), px(76.0), px(44.0));
            canvas.fill(&Path::rect(room), theme.backing);
            let small = self.cached(&(entry.key.clone(), entry.output));
            if let Some(image) = small.and_then(|small| small.image.as_ref()) {
                canvas.image(image, inside(image, room), Sampling::Smooth);
            }
            let left = room.right() + px(12.0);
            let when = format!("{} · {}", entry.day, entry.time);
            theme.text(canvas, &when, left, middle - px(9.0), theme.text);
            let (words, color) = match &entry.link {
                Some((_, day)) if entry.safe => {
                    (format!("In cloud · Link ends {day}"), theme.secondary)
                }
                Some((_, day)) if entry.same => (format!("In cloud until {day}"), theme.warning()),
                Some((_, day)) => (
                    format!("Not the same in cloud · Link ends {day}"),
                    theme.warning(),
                ),
                None => ("Only copy".into(), theme.warning()),
            };
            theme.text(canvas, &words, left, middle + px(9.0), color);
            let size = size_text(entry.bytes + entry.undo);
            let x = list.right() - px(8.0) - theme.measure(canvas, &size).width;
            theme.text(canvas, &size, x, middle, theme.text);
        }
        let content = all.len() as f64 * px(LINE);
        storage.scroll.paint(canvas, theme, list, content);
        canvas.restore();
        let going = self.going();
        let only = going.iter().filter(|entry| !entry.safe).count();
        let bytes = |entry: &&&Entry| entry.bytes + entry.undo;
        let now: u64 = going
            .iter()
            .filter(|entry| entry.safe)
            .map(|e| bytes(&e))
            .sum();
        let later: u64 = going
            .iter()
            .filter(|entry| !entry.safe)
            .map(|e| bytes(&e))
            .sum();
        let y = list.bottom() + px(18.0);
        let mut said = Vec::new();
        if now > 0 {
            said.push(format!("{} free at once", size_text(now)));
        }
        if later > 0 {
            let bin = self.platform.bin();
            said.push(format!("{} when the {bin} is emptied", size_text(later)));
        }
        let color = if only > 0 {
            theme.warning()
        } else {
            theme.secondary
        };
        theme.text(canvas, &said.join(" · "), list.x, y, color);
        storage.back.paint(canvas, theme);
        storage.remove.paint(canvas, theme);
    }
}
