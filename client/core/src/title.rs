use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::canvas::{Canvas, Color, Font, Path, Stroke, TextMeasure};
use crate::event::{Button as Pointer, Event, Key, View};
use crate::geometry::{Point, Rect};
use crate::history::writer::RENAME_FAILED;
use crate::history::{Item, Label};
use crate::keymap::{Keymap, Platform};
use crate::slip::{Hit, Slip, soft};
use crate::surface::{Cursor, Effect, TextField};
use crate::toolbar::icon;
use crate::upload::{Status, Upload};
use crate::widgets::{Button, Face, Theme};

/// Logical: right of the buttons of a macOS window.
const LIGHTS: f64 = 86.0;
const PADDING: f64 = 10.0;

const COPY: usize = 2;
const UPLOAD: usize = 4;
const DELETE: usize = 5;
const LIBRARY: usize = 6;
/// From the pair beside it.
const APART: f64 = 10.0;
/// Beside what was just done, only as long as that is said.
const OFFER: usize = 7;
const OFFER_GAP: f64 = 8.0;
/// Hovered as the buttons are.
const KEPT: usize = 8;
const NAME: usize = 9;
const ACTIONS: [&str; 8] = [
    "edit.undo",
    "edit.redo",
    "edit.copy",
    "edit.save",
    "edit.upload",
    // No hotkey.
    "",
    "library.open",
    "",
];

#[derive(Clone, Debug, PartialEq)]
pub enum Offer {
    Show(PathBuf),
}

pub enum Clicked {
    /// The whole capture.
    Delete,
    Library,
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
    buttons: [Button; 8],
    hovered: Option<usize>,
    may_delete: bool,
    /// From the press until the capture is gone, or stays.
    deleting: bool,
    status: Option<Status>,
    offered: Option<Offer>,
    rest: Option<Rest>,
    label: Label,
    naming: Option<Naming>,
    /// The name, until the release or the movement that tells a click from a drag.
    pressed: Option<Point>,
    /// Names without an answer.
    renaming: usize,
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
struct Rest {
    check: Rect,
    /// With the ground around it, and as much of it as there is room for.
    name: Option<(Rect, String)>,
}

/// The name while it is typed.
struct Naming {
    text: String,
    /// Logical.
    width: f64,
}

/// Logical: of the ground beside and below the name.
const NAME_EDGE: f64 = 4.0;
const NAME_HEIGHT: f64 = 22.0;
const NAME_FIELD: f64 = 190.0;
/// Shorter, a name says nothing.
const NAME_LEAST: usize = 8;
/// Logical: a press that goes further moves the window.
const CLICK: f64 = 3.0;
/// Logical.
const CHECK: f64 = 14.0;
const CHECK_GAP: f64 = 4.0;
/// Logical: with less beside it, the name is in the middle between the buttons, not of the window.
const CALM: f64 = 120.0;
const DROP: Duration = Duration::from_millis(400);
const DROP_EVERY: Duration = Duration::from_secs(1);

/// Green: what the window shows is on the disk.
struct Check {
    kept: bool,
    elapsed: Duration,
    last_drop: Option<Instant>,
}

impl Check {
    fn rests(&self) -> bool {
        self.elapsed == DROP
    }

    fn step(&mut self, passed: Duration) {
        self.elapsed = self.elapsed.saturating_add(passed).min(DROP);
    }

    fn paint(&self, canvas: &mut dyn Canvas, theme: &Theme, center: Point) {
        let tick = |scale: f64| {
            let scale = scale * theme.scale;
            Path::polyline(
                &[(-5.04, 0.56), (-1.4, 4.2), (5.04, -3.36)]
                    .map(|(x, y)| Point::new(center.x + x * scale, center.y + y * scale)),
            )
        };
        let line = |width| Stroke { width, dash: None };
        let ink = if self.kept {
            theme.kept()
        } else {
            theme.secondary.with_alpha(110)
        };
        let width = theme.px(1.8);
        if self.rests() {
            canvas.stroke(&tick(1.0), line(width), ink);
            return;
        }

        let t = self.elapsed.as_secs_f64() / DROP.as_secs_f64();
        let smooth = |t: f64| {
            let t = t.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let p = soft((t / 0.6).min(1.0));
        let scale = 1.28 * smooth(t / 0.38) - 0.28 * smooth((t - 0.38) / 0.43);
        if t < 0.29 {
            let ghost = (255.0 * 0.43 * (1.0 - smooth(t / 0.29))).round() as u8;
            canvas.stroke(&tick(1.0), line(width), theme.secondary.with_alpha(ghost));
        }
        let radius = (1.0 + 8.0 * p + 1.3 * t) * theme.scale;
        let ring = Rect::new(
            center.x - radius,
            center.y - radius,
            2.0 * radius,
            2.0 * radius,
        );
        let alpha = (255.0 * 0.62 * (1.0 - smooth(t))).round() as u8;
        canvas.stroke(
            &Path::ellipse(ring),
            line((1.4 - 0.85 * t) * theme.scale),
            ink.with_alpha(alpha),
        );
        if t > 0.0 {
            let alpha = (f64::from(ink.a) * soft((t / 0.12).min(1.0))).round() as u8;
            canvas.stroke(
                &tick(scale),
                line(width + 1.4 * (1.0 - p) * theme.scale),
                ink.with_alpha(alpha),
            );
        }
    }
}

/// `None`: too little of `name` fits into `room`.
fn cut(theme: &Theme, measure: &dyn TextMeasure, name: &str, room: f64) -> Option<(f64, String)> {
    let width = |text: &str| theme.measure(measure, text).width;
    let whole = width(name);
    if whole <= room {
        return Some((whole, name.into()));
    }
    let mut ends: Vec<_> = name.char_indices().map(|(at, _)| at).collect();
    let short = |end: usize| format!("{}…", name[..end].trim_end());
    ends.truncate(ends.partition_point(|end| width(&short(*end)) <= room));
    let end = *ends.get(NAME_LEAST..)?.last()?;
    let text = short(end);
    Some((width(&text), text))
}

impl Title {
    /// Logical.
    pub const HEIGHT: f64 = 34.0;

    pub fn new(platform: Platform, keymap: Rc<Keymap>, name: String) -> Self {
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
            rest: None,
            label: Label::new(name),
            naming: None,
            pressed: None,
            renaming: 0,
            check: Check {
                kept: true,
                elapsed: DROP,
                last_drop: None,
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
        let x = x + theme.px(APART);
        self.buttons[LIBRARY].control.rect = Rect::new(x, y, height, height);
        let mut right = self.surface.width - theme.px(PADDING);
        for index in (COPY..=UPLOAD).rev() {
            let button = &mut self.buttons[index];
            let width = button.width(&theme, measure);
            button.control.rect = Rect::new(right - width, y, width, height);
            right -= width + theme.px(if index == UPLOAD { 7.0 } else { 0.0 });
        }
        let x = right - theme.px(APART) - height;
        self.buttons[DELETE].control.rect = Rect::new(x, y, height, height);
        self.rest = self.lay_out_rest(measure);
        if self.rest.is_none() {
            self.check.elapsed = DROP;
        }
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
            self.redraw_check(out);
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
        if std::mem::replace(&mut self.check.kept, kept) == kept {
            return;
        }
        self.redraw_check(out);
        let check = &mut self.check;
        let lately = |at: Instant| at.elapsed() < DROP_EVERY;
        if kept
            && written
            && self.rest.is_some()
            && check.rests()
            && !check.last_drop.is_some_and(lately)
        {
            check.last_drop = Some(Instant::now());
            check.elapsed = Duration::ZERO;
            out.push(Effect::Animate);
        }
    }

    fn redraw_check<C>(&self, out: &mut Vec<Effect<C>>) {
        if let Some(Rest { check, .. }) = self.rest {
            // The ring extends past the check by up to 3.575 pt before pixel rounding.
            out.push(Effect::Redraw(check.inset(-4.0 * self.theme.scale - 1.0)));
        }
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
        // That one is over the name, which is pressed to try again.
        let passing = matches!(self.offered, Some(Offer::Show(_)))
            || self.status == Some(Status::Failed(RENAME_FAILED));
        if passing && !taken {
            // The name is not there yet: this press was not for it.
            if self.offered.is_some() && self.naming.is_none() {
                self.rest = None;
            }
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

    /// Of something `width` wide in place of the name.
    fn name_start(&self, width: f64) -> f64 {
        let (left, right) = self.name_room();
        let middle = self.row.width / 2.0 - width / 2.0;
        let beside = ((right - left - width) / 2.0).clamp(0.0, self.theme.px(CALM));
        middle.min(right - beside - width).max(left + beside)
    }

    fn name_room(&self) -> (f64, f64) {
        let gap = self.theme.px(8.0);
        let left = self.buttons[LIBRARY].control.rect.right() + gap;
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

    fn spot_at(&self, at: Point) -> Option<usize> {
        let rest = self.rest.as_ref().filter(|_| self.shows_rest());
        self.button_at(at).or_else(|| {
            let Rest { check, name } = rest?;
            let named = name.as_ref().is_some_and(|(area, _)| area.contains(at));
            named.then_some(NAME).or(check.contains(at).then_some(KEPT))
        })
    }

    fn shows_rest(&self) -> bool {
        self.status.is_none() || self.naming.is_some()
    }

    /// The row itself, between its controls: a window moves by it.
    pub fn is_grip(&self, at: Point) -> bool {
        self.row.contains(at) && matches!(self.spot_at(at), None | Some(KEPT))
    }

    pub fn is_naming(&self) -> bool {
        self.naming.is_some()
    }

    /// Not yet answered by `renamed`: a file given away now would have the old name.
    pub fn is_renaming(&self) -> bool {
        self.renaming > 0
    }

    pub fn label(&self) -> Label {
        self.label.clone()
    }

    /// While a name is typed. `true`: `event` was for it alone; of the keys a chord is left.
    pub fn name_event<C>(
        &mut self,
        event: &Event,
        item: &Item,
        rename: fn(Label) -> C,
        out: &mut Vec<Effect<C>>,
    ) -> bool {
        let Some(naming) = &mut self.naming else {
            return false;
        };
        match event {
            Event::Text(text) => naming.text.clone_from(text),
            Event::KeyDown { key, .. } => match key {
                Key::Escape => {
                    self.drop_name(out);
                }
                Key::Enter | Key::NumpadEnter | Key::Tab => self.keep_name(item, rename, out),
                _ => return false,
            },
            // Beside the text, but in the field.
            Event::PointerDown { at, .. } if self.spot_at(*at) == Some(NAME) => {}
            Event::PointerDown { .. } | Event::Perform(_) | Event::Focus(false) => {
                self.keep_name(item, rename, out);
                return false;
            }
            _ => return false,
        }
        true
    }

    fn start_naming<C>(&mut self, measure: &dyn TextMeasure, out: &mut Vec<Effect<C>>) {
        let shown = self.rest.as_ref().and_then(|rest| rest.name.as_ref());
        let Some((area, _)) = shown.filter(|_| !self.deleting) else {
            return;
        };
        self.naming = Some(Naming {
            text: self.label.name.clone(),
            width: (area.width / self.theme.scale).max(NAME_FIELD),
        });
        self.rest = self.lay_out_rest(measure);
        self.place_field(out);
        self.redraw_hinted(out);
    }

    /// Also after the row has moved under the open field.
    pub fn place_field<C>(&self, out: &mut Vec<Effect<C>>) {
        let area = self.rest.as_ref().and_then(|rest| rest.name.as_ref());
        let (Some(naming), Some((area, _))) = (&self.naming, area) else {
            return;
        };
        let theme = &self.theme;
        let (edge, line) = (theme.px(NAME_EDGE), theme.px(17.0));
        out.push(Effect::EditText(Some(TextField {
            rect: Rect::new(
                area.x + edge,
                (area.y + (area.height - line) / 2.0).round(),
                area.width - 2.0 * edge,
                line,
            ),
            text: naming.text.clone(),
            font: Font {
                size: Theme::TEXT.size * theme.scale,
                ..Theme::TEXT
            },
            color: theme.text,
            multiline: false,
        })));
    }

    fn drop_name<C>(&mut self, out: &mut Vec<Effect<C>>) -> Option<String> {
        self.pressed = None;
        let naming = self.naming.take()?;
        out.push(Effect::EditText(None));
        self.redraw_hinted(out);
        Some(naming.text)
    }

    /// Ends the typing; the order is answered by `renamed`.
    pub fn keep_name<C>(&mut self, item: &Item, rename: fn(Label) -> C, out: &mut Vec<Effect<C>>) {
        let Some(typed) = self.drop_name(out) else {
            return;
        };
        if typed == self.label.name {
            return;
        }
        // Whoever types it does not see that it is added.
        let stem = typed.trim_end().rsplit_once('.');
        let stem = stem.filter(|(_, kind)| kind.eq_ignore_ascii_case(&item.kind()));
        let name = item.name_for(stem.map_or(&*typed, |(stem, _)| stem));
        if name != self.label.name {
            self.renaming += 1;
            self.call(name, out);
            out.push(Effect::Command(rename(self.label())));
        }
    }

    fn call<C>(&mut self, name: String, out: &mut Vec<Effect<C>>) {
        self.label = Label::new(name.clone());
        out.extend([Effect::Title(name), Effect::Redraw(self.row)]);
    }

    pub fn renamed<C>(
        &mut self,
        item: &mut Item,
        renamed: Result<Item, &'static str>,
        out: &mut Vec<Effect<C>>,
    ) {
        self.renaming = self.renaming.saturating_sub(1);
        match renamed {
            // Of edits it can know less than the window.
            Ok(renamed) => item.meta.name = renamed.meta.name,
            Err(why) => self.tell(Some(Status::Failed(why)), out),
        }
        if self.renaming == 0 && (self.label.is_refused() || self.label.name != item.name()) {
            self.call(item.name(), out);
        }
    }

    fn redraw_hinted<C>(&self, out: &mut Vec<Effect<C>>) {
        let room = self.theme.px(Theme::HINT + 12.0);
        out.push(Effect::Redraw(Rect {
            height: self.row.height + room,
            ..self.row
        }));
    }

    pub fn event<C>(
        &mut self,
        event: &Event,
        measure: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) -> Option<Clicked> {
        let hovered = match *event {
            Event::PointerMove { at, .. } => self.spot_at(at),
            Event::PointerLeave => None,
            _ => self.hovered,
        };
        if hovered != self.hovered {
            if hovered == Some(NAME) {
                out.push(Effect::Cursor(Cursor::Text));
            } else if self.hovered == Some(NAME) {
                out.push(Effect::Cursor(Cursor::Arrow));
            }
            self.hovered = hovered;
            self.redraw_hinted(out);
        }
        let far = self.theme.px(CLICK);
        let is_far = |from: Point, at: Point| (at.x - from.x).hypot(at.y - from.y) >= far;
        match *event {
            Event::PointerDown { at, .. } => {
                let on_name = self.spot_at(at) == Some(NAME);
                self.pressed = (on_name && !self.is_naming()).then_some(at);
            }
            Event::PointerMove { at, .. } => {
                if self.pressed.take_if(|from| is_far(*from, at)).is_some() {
                    out.push(Effect::MoveWindow);
                }
            }
            Event::PointerUp {
                at,
                button: Pointer::Primary,
                ..
            } => {
                let pressed = self.pressed.take();
                if pressed.is_some_and(|from| !is_far(from, at)) {
                    self.start_naming(measure, out);
                }
            }
            _ => {}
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
                    _ if index == LIBRARY => Clicked::Library,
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
        let theme = &{ self.theme };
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
        for index in [DELETE, LIBRARY] {
            theme.group(canvas, self.buttons[index].control.rect);
        }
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
            let of = match index {
                KEPT => self.rest.as_ref().map(|rest| rest.check),
                NAME => self
                    .rest
                    .as_ref()
                    .and_then(|rest| Some(rest.name.as_ref()?.0)),
                _ => Some(self.buttons[index].control.rect),
            };
            if let Some(of) = of {
                theme.hint(canvas, &hint, of, self.row, self.surface);
            }
        }
    }

    fn hint(&self, index: usize) -> String {
        match index {
            DELETE => "Delete".into(),
            KEPT => "In Library".into(),
            NAME => "Rename".into(),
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

    /// An offer says all in its button. In the row the hint of the name would take its place.
    fn hinted(&self) -> Option<usize> {
        self.hovered.filter(|index| match *index {
            OFFER => false,
            NAME => !self.hint_in_row && self.shows_rest() && !self.is_naming(),
            KEPT => self.shows_rest() && !self.is_naming(),
            _ => true,
        })
    }

    fn lay_out_rest(&self, measure: &dyn TextMeasure) -> Option<Rest> {
        let theme = &self.theme;
        let (left, right) = self.name_room();
        let (side, gap, edge) = (theme.px(CHECK), theme.px(CHECK_GAP), theme.px(NAME_EDGE));
        let room = right - left;
        let beside = room - side - gap;
        let named = match &self.naming {
            Some(naming) => Some((theme.px(naming.width).min(beside), String::new())),
            None => cut(theme, measure, &self.label.name, beside),
        };
        let width = side + named.as_ref().map_or(0.0, |(width, _)| gap + width);
        (width <= room).then(|| {
            let x = self.name_start(width).round();
            let check = Rect::new(x, (self.row.height - side) / 2.0, side, side);
            let height = theme.px(NAME_HEIGHT);
            let y = ((self.row.height - height) / 2.0).round();
            let name = named.map(|(width, text)| {
                // The name itself stands `gap` from the check, the field does too.
                let edge = if self.is_naming() { 0.0 } else { edge };
                let x = check.right() + gap - edge;
                (Rect::new(x, y, width + 2.0 * edge, height), text)
            });
            Rest { check, name }
        })
    }

    /// The check alone where the name has no room.
    fn paint_rest(&self, canvas: &mut dyn Canvas) {
        let theme = &self.theme;
        let Some(Rest { check, name }) = &self.rest else {
            return;
        };
        let center = check.center();
        if let Some((area, text)) = name {
            let shape = Path::rounded_rect(*area, theme.px(6.0));
            let hovered = self.hovered == Some(NAME);
            if hovered || self.is_naming() {
                let ground = match (self.platform, self.is_naming()) {
                    // That of its text field.
                    (Platform::Windows, true) if theme.dark => Color::BLACK,
                    (Platform::Windows, true) => Color::WHITE,
                    _ => theme.text.with_alpha(20),
                };
                canvas.fill(&shape, ground);
            }
            if self.is_naming() {
                let line = Stroke {
                    width: theme.px(1.0),
                    dash: None,
                };
                canvas.stroke(&shape, line, theme.accent);
            }
            let color = if hovered { theme.text } else { theme.secondary };
            theme.text(canvas, text, area.x + theme.px(NAME_EDGE), center.y, color);
        }
        self.check.paint(canvas, theme, center);
    }

    fn paint_name(&mut self, canvas: &mut dyn Canvas) {
        self.rest = self.lay_out_rest(canvas);
        let theme = &self.theme;
        if self.is_naming() {
            return self.paint_rest(canvas);
        }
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
