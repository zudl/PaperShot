use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::canvas::{Canvas, Path, Stroke, TextMeasure};
use crate::event::{Event, View};
use crate::geometry::{Point, Rect};
use crate::keymap::{Keymap, Platform};
use crate::slip::{Hit, Slip, drawn, soft};
use crate::surface::Effect;
use crate::toolbar::icon;
use crate::upload::{Status, Upload};
use crate::widgets::{Button, Face, Theme};

/// Logical: right of the buttons of a macOS window.
const LIGHTS: f64 = 86.0;
const PADDING: f64 = 10.0;

const COPY: usize = 2;
const UPLOAD: usize = 4;
const DELETE: usize = 5;
/// From the pair beside it.
const APART: f64 = 10.0;
/// Beside what was just done, only as long as that is said.
const OFFER: usize = 6;
const OFFER_GAP: f64 = 8.0;
const ACTIONS: [&str; 7] = [
    "edit.undo",
    "edit.redo",
    "edit.copy",
    "edit.save",
    "edit.upload",
    // Neither has a hotkey.
    "",
    "",
];

#[derive(Clone, Debug, PartialEq)]
pub enum Offer {
    Show(PathBuf),
}

pub enum Clicked {
    /// The whole capture.
    Delete,
    Action(&'static str),
    Show(PathBuf),
    Open(String),
    CopyLink(Upload),
}

pub struct Title {
    platform: Platform,
    keymap: Rc<Keymap>,
    theme: Theme,
    surface: Rect,
    row: Rect,
    buttons: [Button; 7],
    hovered: Option<usize>,
    may_delete: bool,
    /// From the press until the capture is gone, or stays.
    deleting: bool,
    status: Option<Status>,
    offered: Option<Offer>,
    check: Check,
    pub slip: Slip,
    /// A player covers what is painted below the row.
    pub hint_in_row: bool,
}

pub(crate) fn show_label(platform: Platform) -> &'static str {
    match platform {
        Platform::Mac => "Show in Finder",
        Platform::Windows => "Show in Explorer",
        Platform::Linux => "Show in Folder",
    }
}

/// While there is nothing else to say.
const REST: &str = "In Library";
/// Logical.
const CHECK: f64 = 14.0;
const CHECK_GAP: f64 = 4.0;
/// Seconds.
const FADE: f64 = 0.25;
const DRAW: f64 = 0.35;
const DRAW_EVERY: Duration = Duration::from_secs(1);

/// Green: what the window shows is on the disk.
struct Check {
    kept: bool,
    /// 0 to 1, in time.
    green: f64,
    drawn: f64,
    last_drawn: Option<Instant>,
}

impl Check {
    fn rests(&self) -> bool {
        self.green == f64::from(u8::from(self.kept)) && self.drawn == 1.0
    }

    fn step(&mut self, passed: Duration) {
        let passed = passed.as_secs_f64();
        let fade = passed / FADE;
        let to = f64::from(u8::from(self.kept));
        self.green += (to - self.green).clamp(-fade, fade);
        self.drawn = (self.drawn + passed / DRAW).min(1.0);
    }

    fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme, to: Rect) {
        let p = |x: f64, y: f64| Point::new(to.x + x * to.width, to.y + y * to.height);
        let tick = [p(0.14, 0.54), p(0.4, 0.8), p(0.86, 0.26)];
        let line = Stroke {
            width: theme.px(1.8),
            dash: None,
        };
        if self.green < 1.0 || self.drawn < 1.0 {
            canvas.stroke(&drawn(tick, 1.0), line, theme.secondary.with_alpha(110));
        }
        if self.green > 0.0 && self.drawn > 0.0 {
            let green = theme.kept().with_alpha((self.green * 255.0).round() as u8);
            canvas.stroke(&drawn(tick, soft(self.drawn)), line, green);
        }
    }
}

impl Title {
    /// Logical.
    pub const HEIGHT: f64 = 34.0;

    pub fn new(platform: Platform, keymap: Rc<Keymap>) -> Self {
        let mut buttons = ACTIONS.map(|id| Button::new(Face::Icon(icon(id))));
        buttons[COPY].face = Face::Quiet("Copy".into());
        buttons[COPY + 1].face = Face::Quiet("Save As…".into());
        buttons[UPLOAD].face = Face::Primary("Upload".into());
        buttons[DELETE].face = Face::Danger(icon("delete"));
        Self {
            platform,
            keymap,
            theme: Theme::new(View::default()),
            surface: Rect::default(),
            row: Rect::default(),
            buttons,
            hovered: None,
            may_delete: true,
            deleting: false,
            status: None,
            offered: None,
            check: Check {
                kept: true,
                green: 1.0,
                drawn: 1.0,
                last_drawn: None,
            },
            slip: Slip::new(Theme::new(View::default())),
            hint_in_row: false,
        }
    }

    pub fn rebind(&mut self, keymap: Rc<Keymap>) {
        self.keymap = keymap;
    }

    pub fn set_view(&mut self, view: View, measure: &dyn TextMeasure) {
        let theme = Theme::new(view);
        self.theme = theme;
        self.surface = Rect::new(0.0, 0.0, view.size.width, view.size.height);
        self.row = Rect {
            height: theme.px(Self::HEIGHT),
            ..self.surface
        };
        let height = theme.px(24.0);
        let y = ((self.row.height - height) / 2.0).round();
        let mut x = theme.px(match self.platform {
            Platform::Mac => LIGHTS,
            Platform::Windows | Platform::Linux => PADDING,
        });
        for button in &mut self.buttons[..COPY] {
            button.control.rect = Rect::new(x, y, height, height);
            x += height;
        }
        let mut right = self.surface.width - theme.px(PADDING);
        for index in (COPY..=UPLOAD).rev() {
            let button = &mut self.buttons[index];
            let width = button.width(&theme, measure);
            button.control.rect = Rect::new(right - width, y, width, height);
            right -= width + theme.px(if index == UPLOAD { 7.0 } else { 0.0 });
        }
        let x = right - theme.px(APART) - height;
        self.buttons[DELETE].control.rect = Rect::new(x, y, height, height);
        if self.offered.is_some() {
            self.place_offer(measure);
        }
        let right = self.buttons[UPLOAD].control.rect.right();
        self.slip
            .place(theme, Point::new(right, self.row.bottom()), measure);
    }

    /// What becomes of the upload.
    pub fn upload<C>(&mut self, status: Status, out: &mut Vec<Effect<C>>) {
        // What has failed beside it stays, and what waits for its button.
        if matches!(self.status, Some(Status::Said(_))) && self.offered.is_none() {
            self.tell(None, out);
        }
        self.slip.tell(status);
        self.move_slip(out);
    }

    /// The upload is no longer of what the window shows, or its answer was read.
    pub fn let_go<C>(&mut self, out: &mut Vec<Effect<C>>) {
        if self.slip.status().is_some() || self.slip.is_busy() {
            self.slip.let_go();
            self.move_slip(out);
        }
    }

    /// For an `Esc` that would close the window. `true`: it only sends the strip back.
    pub fn dismiss<C>(&mut self, out: &mut Vec<Effect<C>>) -> bool {
        let ends = self.slip.status().is_some() && !self.slip.is_busy();
        if ends {
            self.let_go(out);
        }
        ends
    }

    pub fn compare_clipboard<C>(&mut self, change: isize, out: &mut Vec<Effect<C>>) {
        if self.slip.compare(change) {
            out.extend([self.slip.redraw(), Effect::Animate]);
        }
    }

    /// The answer to `Effect::Animate`.
    pub fn step<C>(
        &mut self,
        passed: Duration,
        measure: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) {
        let filled = self.slip.progress().is_some();
        let seen = self.slip.is_seen();
        let mut moves = self.slip.step(passed, measure);
        if seen || self.slip.is_seen() {
            out.push(self.slip.redraw());
        }
        if !self.check.rests() {
            self.check.step(passed);
            moves |= !self.check.rests();
            out.push(self.redraw_name());
        }
        if filled {
            out.push(self.buttons[UPLOAD].control.redraw());
        }
        if moves {
            out.push(Effect::Animate);
        }
    }

    /// `written`: just now, which is shown once.
    pub fn keep<C>(&mut self, kept: bool, written: bool, out: &mut Vec<Effect<C>>) {
        let check = &mut self.check;
        if std::mem::replace(&mut check.kept, kept) == kept {
            return;
        }
        let lately = |at: Instant| at.elapsed() < DRAW_EVERY;
        if kept && written && !check.last_drawn.is_some_and(lately) {
            check.last_drawn = Some(Instant::now());
            (check.green, check.drawn) = (1.0, 0.0);
        }
        out.extend([self.redraw_name(), Effect::Animate]);
    }

    fn redraw_name<C>(&self) -> Effect<C> {
        let (left, right) = self.name_room();
        Effect::Redraw(Rect {
            x: left,
            width: (right - left).max(0.0),
            ..self.row
        })
    }

    fn move_slip<C>(&mut self, out: &mut Vec<Effect<C>>) {
        let upload = &mut self.buttons[UPLOAD].control;
        upload.enabled = !self.slip.is_busy();
        out.extend([upload.redraw(), Effect::Animate]);
    }

    pub fn offer<C>(
        &mut self,
        status: Status,
        offer: Offer,
        measure: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) {
        self.tell(Some(status), out);
        self.buttons[OFFER].face = Face::Plain(show_label(self.platform).into());
        self.offered = Some(offer);
        self.place_offer(measure);
        out.push(Effect::Redraw(self.row));
    }

    /// The next press or key ends the offer, except the press on it. A failure stays.
    pub fn withdraw<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) {
        let taken = matches!(*event, Event::PointerDown { at, .. }
            if self.button_at(at) == Some(OFFER));
        let passing = matches!(self.offered, Some(Offer::Show(_)));
        if passing && !taken {
            self.tell(None, out);
        }
    }

    fn place_offer(&mut self, measure: &dyn TextMeasure) {
        let theme = self.theme;
        let said = self.status.as_ref().map(Status::text).unwrap_or_default();
        let said = theme.measure(measure, &said).width + theme.px(OFFER_GAP);
        let width = self.buttons[OFFER].width(&theme, measure);
        let x = self.name_start(said + width) + said;
        let beside = self.buttons[COPY].control.rect;
        self.buttons[OFFER].control.rect = Rect { x, width, ..beside };
    }

    /// Of something `width` wide in place of the name: in the middle, unless a button is there.
    fn name_start(&self, width: f64) -> f64 {
        let (left, right) = self.name_room();
        let middle = self.row.width / 2.0 - width / 2.0;
        middle.min(right - width).max(left)
    }

    fn name_room(&self) -> (f64, f64) {
        let gap = self.theme.px(8.0);
        let left = self.buttons[COPY - 1].control.rect.right() + gap;
        (left, self.buttons[DELETE].control.rect.x - gap)
    }

    pub fn show<C>(&mut self, undo: bool, redo: bool, uncopied: bool, out: &mut Vec<Effect<C>>) {
        for (button, enabled) in self.buttons.iter_mut().zip([undo, redo]) {
            if std::mem::replace(&mut button.control.enabled, enabled) != enabled {
                out.push(button.control.redraw());
            }
        }
        let copy = &mut self.buttons[COPY];
        if matches!(copy.face, Face::Lit(_)) != uncopied {
            let face = if uncopied { Face::Lit } else { Face::Quiet };
            copy.face = face("Copy".into());
            out.push(copy.control.redraw());
        }
    }

    #[cfg(test)]
    pub fn is_kept(&self) -> bool {
        self.check.kept
    }

    #[cfg(test)]
    pub fn is_lit(&self) -> bool {
        matches!(self.buttons[COPY].face, Face::Lit(_))
    }

    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    pub fn tell<C>(&mut self, status: Option<Status>, out: &mut Vec<Effect<C>>) {
        if status.is_some() && self.slip.is_copied() {
            self.let_go(out);
        }
        if self.status == status {
            return;
        }
        self.offered = None;
        self.buttons[OFFER].control.rect = Rect::default();
        self.hovered.take_if(|index| *index == OFFER);
        self.status = status;
        out.push(Effect::Redraw(self.row));
    }

    pub fn contains(&self, at: Point) -> bool {
        self.row.contains(at) || self.slip.contains(at)
    }

    fn button_at(&self, at: Point) -> Option<usize> {
        let mut buttons = self.buttons.iter();
        buttons.position(|button| button.control.rect.contains(at))
    }

    /// The row itself, between its controls: a window moves by it.
    pub fn is_grip(&self, at: Point) -> bool {
        self.row.contains(at) && self.button_at(at).is_none()
    }

    pub fn event<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) -> Option<Clicked> {
        let hovered = match *event {
            Event::PointerMove { at, .. } => self.button_at(at),
            Event::PointerLeave => None,
            _ => self.hovered,
        };
        if hovered != self.hovered {
            self.hovered = hovered;
            let room = self.theme.px(Theme::HINT + 12.0);
            out.push(Effect::Redraw(Rect {
                height: self.row.height + room,
                ..self.row
            }));
        }
        let mut clicked = match (self.slip.event(event, out), self.slip.status()) {
            (Some(Hit::Link), Some(Status::Linked { link, .. })) => {
                Some(Clicked::Open(link.url.clone()))
            }
            (Some(Hit::Button), Some(Status::Linked { link, .. })) => {
                Some(Clicked::CopyLink(link.clone()))
            }
            (Some(Hit::Button), _) => Some(Clicked::Action(ACTIONS[UPLOAD])),
            _ => None,
        };
        for (index, button) in self.buttons.iter_mut().enumerate() {
            if button.event(event, out) {
                clicked = Some(match &self.offered {
                    Some(Offer::Show(file)) if index == OFFER => Clicked::Show(file.clone()),
                    _ if index == DELETE => Clicked::Delete,
                    _ => Clicked::Action(ACTIONS[index]),
                });
            }
        }
        if matches!(clicked, Some(Clicked::Delete)) {
            self.deleting = true;
            self.show_delete(out);
        }
        clicked
    }

    pub fn paint(&mut self, canvas: &mut dyn Canvas) {
        self.slip.paint(canvas);
        let theme = &self.theme;
        theme.bar(canvas, self.row);
        let line = theme.px(1.0);
        let edge = Rect {
            y: self.row.bottom() - line,
            height: line,
            ..self.row
        };
        canvas.fill(&Path::rect(edge), theme.edge());
        self.paint_name(canvas);
        for [left, right] in self.buttons[..UPLOAD].as_chunks::<2>().0 {
            theme.group(
                canvas,
                crate::document::union(left.control.rect, right.control.rect),
            );
        }
        theme.group(canvas, self.buttons[DELETE].control.rect);
        let shown = &self.buttons[..OFFER + usize::from(self.offered.is_some())];
        for (index, button) in shown.iter().enumerate() {
            match self.slip.progress().filter(|_| index == UPLOAD) {
                Some(done) => button.paint_filling(canvas, theme, done),
                None => button.paint(canvas, theme),
            }
        }
        if let Some(index) = self
            .hinted()
            .filter(|_| !self.hint_in_row && !self.slip.is_seen())
        {
            let hint = self.hint(index);
            let of = self.buttons[index].control.rect;
            theme.hint(canvas, &hint, of, self.row, self.surface);
        }
    }

    fn hint(&self, index: usize) -> String {
        match index {
            DELETE => "Delete".into(),
            _ => self.keymap.hint(ACTIONS[index], self.platform),
        }
    }

    #[cfg(test)]
    pub fn trash(&self) -> Point {
        let Rect { x, y, .. } = self.buttons[DELETE].control.rect;
        Point::new(x + 1.0, y + 1.0)
    }

    #[cfg(test)]
    pub fn deletes(&self) -> bool {
        self.buttons[DELETE].control.enabled
    }

    pub fn may_delete<C>(&mut self, may: bool, out: &mut Vec<Effect<C>>) {
        self.may_delete = may;
        self.show_delete(out);
    }

    pub fn is_deleting(&self) -> bool {
        self.deleting
    }

    /// `failed`: beside it no strip, whose button would upload the capture.
    pub fn stays<C>(&mut self, failed: Option<&'static str>, out: &mut Vec<Effect<C>>) {
        self.deleting = false;
        self.show_delete(out);
        if let Some(why) = failed {
            self.let_go(out);
            self.tell(Some(Status::Failed(why)), out);
        }
    }

    fn show_delete<C>(&mut self, out: &mut Vec<Effect<C>>) {
        let enabled = self.may_delete && !self.deleting;
        let control = &mut self.buttons[DELETE].control;
        if std::mem::replace(&mut control.enabled, enabled) != enabled {
            out.push(control.redraw());
        }
    }

    /// An offer says all in its button.
    fn hinted(&self) -> Option<usize> {
        self.hovered.filter(|index| *index != OFFER)
    }

    /// The check alone where the words have no room.
    fn paint_rest(&self, canvas: &mut dyn Canvas) {
        let theme = &self.theme;
        let (left, right) = self.name_room();
        let side = theme.px(CHECK);
        let beside = theme.px(CHECK_GAP) + theme.measure(canvas, REST).width;
        let worded = side + beside <= right - left;
        let width = if worded { side + beside } else { side };
        if width > right - left {
            return;
        }
        let x = self.name_start(width).round();
        let middle = self.row.height / 2.0;
        let check = Rect::new(x, (middle - side / 2.0).round(), side, side);
        self.check.paint(canvas, theme, check);
        if worded {
            let x = check.right() + theme.px(CHECK_GAP);
            theme.text(canvas, REST, x, middle, theme.secondary);
        }
    }

    fn paint_name(&self, canvas: &mut dyn Canvas) {
        let theme = &self.theme;
        let (left, right) = self.name_room();
        let hint = self
            .hinted()
            .filter(|_| self.hint_in_row && self.offered.is_none())
            .filter(|_| !matches!(self.status, Some(Status::Failed(_))));
        let (text, color) = match &self.status {
            _ if let Some(index) = hint => (self.hint(index), theme.secondary),
            Some(status) => (status.text(), theme.text),
            None => return self.paint_rest(canvas),
        };
        let width = theme.measure(canvas, &text).width;
        let room = Rect::new(left, self.row.y, (right - left).max(0.0), self.row.height);
        let offer = self.buttons[OFFER].control.rect;
        let x = if offer.width > 0.0 {
            offer.x - theme.px(OFFER_GAP) - width
        } else {
            self.name_start(width)
        };
        canvas.save();
        canvas.clip(&Path::rect(room));
        theme.text(canvas, &text, x, self.row.height / 2.0, color);
        canvas.restore();
    }
}
