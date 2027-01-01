use std::time::Duration;

use crate::canvas::{Canvas, Color, Path, Segment, Stroke, TextMeasure};
use crate::event::{Button as Pointer, Event};
use crate::geometry::{Point, Rect, Transform};
use crate::surface::Effect;
use crate::upload::Status;
use crate::upload::flow::{CHANGED, LINK_DELETED, MOVED};
use crate::widgets::{Button, Face, Theme};

/// How long a copied link stays, and at least after the pointer has left it.
const STAY: Duration = Duration::from_secs(5);
const LINGER: Duration = Duration::from_secs(3);

/// Seconds.
const SLIDE: f64 = 0.25;
const TICK: f64 = 0.22;
/// How fast the painted progress follows the real one.
const FOLLOW: f64 = 0.08;

/// Logical.
pub const HEIGHT: f64 = 34.0;
const PADDING: f64 = 12.0;
const GAP: f64 = 6.0;
const MARK: f64 = 16.0;
const RADIUS: f64 = 10.0;
const SHADOW: f64 = 4.0;
/// A longer link is shortened.
const WIDEST: f64 = 380.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Link,
    Button,
}

pub struct Slip {
    theme: Theme,
    /// The end of the title row, and of the button in it.
    corner: Point,
    /// Kept while it goes.
    said: Option<Status>,
    wanted: bool,
    /// 0 to 1, in time.
    out: f64,
    ticked: f64,
    /// Of an upload at work.
    target: Option<f64>,
    done: f64,
    button: Button,
    /// Once it is out.
    area: Rect,
    link: Rect,
    shown: String,
    pointer: Option<Point>,
    pressed: bool,
    /// The geometry is of what was said before.
    stale: bool,
    /// How long until `expires`, from now; the surface takes it.
    pub stay: Option<Duration>,
    /// Is the link still on the clipboard? The surface takes it.
    pub check: bool,
    /// Its shadow is under the player: a line takes its place.
    pub outlined: bool,
}

pub(crate) fn soft(part: f64) -> f64 {
    1.0 - (1.0 - part).powi(3)
}

/// The first `part` of the length of `lines`.
pub(crate) fn drawn(lines: [Point; 3], part: f64) -> Path {
    let [a, b, c] = lines;
    let length = |from: Point, to: Point| (to.x - from.x).hypot(to.y - from.y);
    let along = |from: Point, to: Point, part: f64| {
        Point::new(
            from.x + (to.x - from.x) * part,
            from.y + (to.y - from.y) * part,
        )
    };
    let first = length(a, b) / (length(a, b) + length(b, c));
    if part <= first {
        Path::polyline(&[a, along(a, b, part / first)])
    } else {
        Path::polyline(&[a, b, along(b, c, (part - first) / (1.0 - first))])
    }
}

/// Without the scheme; the host loses its middle until all `fits`, the path stays whole.
fn shortened(url: &str, fits: impl Fn(&str) -> bool) -> String {
    let url = url.split_once("://").map_or(url, |(_, rest)| rest);
    if fits(url) {
        return url.into();
    }
    let (host, path) = url.split_at(url.find('/').unwrap_or(url.len()));
    let host: Vec<char> = host.chars().collect();
    let cut = |keep: usize| {
        let (head, tail) = (keep.div_ceil(2), keep / 2);
        let [head, tail] = [&host[..head], &host[host.len() - tail..]].map(String::from_iter);
        format!("{head}…{tail}{path}")
    };
    let mut lengths = (0..host.len()).rev().map(cut);
    lengths.find(|link| fits(link)).unwrap_or_else(|| cut(0))
}

impl Slip {
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            corner: Point::default(),
            said: None,
            wanted: false,
            out: 0.0,
            ticked: 0.0,
            target: None,
            done: 0.0,
            button: Button::new(Face::Primary(String::new())),
            area: Rect::default(),
            link: Rect::default(),
            shown: String::new(),
            pointer: None,
            pressed: false,
            stale: false,
            stay: None,
            check: false,
            outlined: false,
        }
    }

    pub fn place(&mut self, theme: Theme, corner: Point, measure: &dyn TextMeasure) {
        (self.theme, self.corner) = (theme, corner);
        self.lay_out(measure);
    }

    /// `None`: nothing, or it is on its way back.
    pub fn status(&self) -> Option<&Status> {
        self.said.as_ref().filter(|_| self.wanted)
    }

    pub fn is_seen(&self) -> bool {
        self.out > 0.0
    }

    /// For the button that was pressed.
    pub fn progress(&self) -> Option<f64> {
        self.target.map(|_| self.done)
    }

    /// An upload runs or waits for the sign-in: only an edit ends that.
    pub fn is_busy(&self) -> bool {
        matches!(self.status(), Some(Status::Connecting))
            || self.target.is_some() && !self.is_linked()
    }

    fn is_linked(&self) -> bool {
        matches!(self.status(), Some(Status::Linked { .. }))
    }

    fn has_receipt(&self) -> bool {
        matches!(
            self.said,
            Some(Status::Linked {
                receipt: Some(_),
                ..
            })
        )
    }

    pub fn is_copied(&self) -> bool {
        self.wanted && self.has_receipt()
    }

    pub fn ask(&mut self) {
        self.check |= self.is_copied();
    }

    /// `true`: the link is no longer on the clipboard, which is at `change`.
    pub fn compare(&mut self, change: isize) -> bool {
        let Some(Status::Linked { receipt, .. }) = &mut self.said else {
            return false;
        };
        let lost = receipt.take_if(|at| *at != change).is_some();
        if lost {
            self.stay = None;
            self.stale = true;
        }
        lost
    }

    pub fn tell(&mut self, status: Status) {
        self.stay = None;
        match status {
            Status::Uploading(done) => {
                if self.target.is_none() || self.is_linked() {
                    self.done = 0.0;
                }
                self.target = Some(done.clamp(0.0, 1.0));
                self.wanted = false;
                return;
            }
            // The button fills up while the link comes.
            Status::Linked { .. } => self.target = self.target.map(|_| 1.0),
            _ => self.target = None,
        }
        self.said = Some(status);
        self.wanted = true;
        self.ticked = 0.0;
        self.stale = true;
        self.pressed = false;
        self.link = Rect::default();
        self.check = self.is_seen() && self.is_copied();
        self.stay = self.is_copied().then_some(STAY);
        let label = match self.said {
            Some(Status::Refused(_)) => "Connect",
            Some(Status::Failed(CHANGED | MOVED | LINK_DELETED)) => "Upload",
            Some(Status::Failed(_)) => "Try Again",
            _ => "Copy",
        };
        self.button = Button::new(Face::Primary(label.into()));
    }

    pub fn let_go(&mut self) {
        self.wanted = false;
        self.target = None;
        self.stay = None;
    }

    /// `true`: its time is over.
    pub fn expires(&self) -> bool {
        let held = self.pointer.is_some_and(|at| self.contains(at));
        self.is_copied() && !held
    }

    /// `true`: it goes on.
    pub fn step(&mut self, passed: Duration, measure: &dyn TextMeasure) -> bool {
        let passed = passed.as_secs_f64();
        let toward = |at: &mut f64, to: f64, time: f64| {
            let step = passed / time;
            *at += (to - *at).clamp(-step, step);
            *at != to
        };
        let to = if self.wanted { 1.0 } else { 0.0 };
        let hidden = !self.is_seen();
        let mut moves = toward(&mut self.out, to, SLIDE);
        if hidden && self.is_seen() {
            self.ask();
        }
        if !moves && !self.wanted {
            self.said = None;
        }
        // The eye is there only by then.
        if self.out > 0.6 && self.is_copied() {
            moves |= toward(&mut self.ticked, 1.0, TICK);
        }
        if let Some(target) = self.target {
            self.done += (target - self.done) * (1.0 - (-passed / FOLLOW).exp());
            if (target - self.done).abs() < 0.004 {
                self.done = target;
                if self.is_linked() {
                    self.target = None;
                }
            } else {
                moves = true;
            }
        }
        if self.stale {
            self.lay_out(measure);
        }
        moves
    }

    fn has_button(&self) -> bool {
        !self.has_receipt() && !matches!(self.said, None | Some(Status::Connecting))
    }

    fn lay_out(&mut self, measure: &dyn TextMeasure) {
        self.stale = false;
        let theme = self.theme;
        let width = |text: &str| theme.measure(measure, text).width;
        let Some(said) = &self.said else {
            self.area = Rect::default();
            self.link = Rect::default();
            return;
        };
        let button = self.button.width(&theme, measure);
        let end = theme.px(5.0);
        let mut beside = theme.px(PADDING + MARK + GAP);
        beside += if self.has_button() {
            theme.px(PADDING) + button + end
        } else {
            theme.px(PADDING)
        };
        let text = if let Status::Linked { link, receipt } = said {
            if receipt.is_some() {
                beside += theme.px(2.0 * GAP) + width(COPIED);
            }
            let room = theme.px(WIDEST).min(self.corner.x - theme.px(GAP)) - beside;
            self.shown = shortened(&link.url, |link| width(link) <= room);
            width(&self.shown)
        } else {
            width(&said.text())
        };
        let all = (text + beside).ceil();
        let Point { x: right, y } = self.corner;
        self.area = Rect::new(right - all, y, all, theme.px(HEIGHT));
        self.link = if matches!(said, Status::Linked { .. }) {
            let x = self.area.x + theme.px(PADDING + MARK + GAP);
            Rect {
                x,
                width: text,
                ..self.area
            }
        } else {
            Rect::default()
        };
        let height = theme.px(24.0);
        let y = y + theme.px((HEIGHT - 24.0) / 2.0);
        self.button.control.rect = Rect::new(right - end - button, y, button, height);
    }

    /// How far it still is from its place.
    fn away(&self) -> f64 {
        ((self.area.height + self.theme.px(SHADOW)) * (1.0 - soft(self.out))).round()
    }

    /// What it covers now, with the radius of its corners; those at the top are under the row.
    pub fn cover(&self) -> Option<(Rect, f64)> {
        let radius = self.theme.px(RADIUS);
        self.is_seen().then(|| {
            let behind = Rect {
                y: self.area.y - 2.0 * radius - self.away(),
                height: self.area.height + 2.0 * radius,
                ..self.area
            };
            (behind, radius)
        })
    }

    pub fn redraw<C>(&self) -> Effect<C> {
        Effect::Redraw(Rect {
            x: 0.0,
            y: self.corner.y,
            width: self.corner.x + self.theme.px(SHADOW),
            height: self.theme.px(HEIGHT + SHADOW),
        })
    }

    pub fn contains(&self, at: Point) -> bool {
        self.wanted && self.is_seen() && self.area.contains(self.under(at))
    }

    /// `at` on the strip as it is laid out; outside of it where the title row covers it.
    fn under(&self, at: Point) -> Point {
        let hidden = at.y < self.corner.y;
        let y = if hidden { -1.0 } else { at.y + self.away() };
        Point { y, ..at }
    }

    fn over_link(&self) -> bool {
        self.pointer
            .is_some_and(|at| self.link.contains(self.under(at)))
    }

    pub fn event<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) -> Option<Hit> {
        let over = |slip: &Self| slip.pointer.is_some_and(|at| slip.contains(at));
        let was = (over(self), self.over_link());
        let mut event = event.clone();
        match &mut event {
            Event::PointerMove { at, .. }
            | Event::PointerDown { at, .. }
            | Event::PointerUp { at, .. } => {
                self.pointer = Some(*at);
                *at = self.under(*at);
            }
            Event::PointerLeave => self.pointer = None,
            _ => {}
        }
        if !self.wanted {
            return None;
        }
        let is = (over(self), self.over_link());
        if is.0 && !was.0 {
            self.ask();
        } else if was.0 && !is.0 && self.is_copied() {
            self.stay = Some(LINGER);
        }
        if was.1 != is.1 {
            out.push(self.redraw());
        }
        if self.has_button() && self.button.event(&event, out) {
            return Some(Hit::Button);
        }
        match event {
            Event::PointerDown {
                button: Pointer::Primary,
                ..
            } => self.pressed = is.1,
            Event::PointerUp {
                button: Pointer::Primary,
                ..
            } if std::mem::take(&mut self.pressed) && is.1 => return Some(Hit::Link),
            _ => {}
        }
        None
    }

    /// Before the title row.
    pub fn paint(&mut self, canvas: &mut dyn Canvas) {
        if self.stale {
            self.lay_out(canvas);
        }
        let (Some(said), Some((cover, radius))) = (&self.said, self.cover()) else {
            return;
        };
        let theme = &self.theme;
        theme.float(canvas, cover);
        if self.outlined {
            let line = theme.px(1.0).round();
            let stroke = Stroke {
                width: line,
                dash: None,
            };
            let rim = Path::rounded_rect(cover.inset(line / 2.0), radius - line / 2.0);
            canvas.stroke(&rim, stroke, theme.edge());
        }
        canvas.save();
        canvas.transform(Transform {
            scale_x: 1.0,
            scale_y: 1.0,
            dx: 0.0,
            dy: -self.away(),
        });
        let side = theme.px(MARK);
        let middle = self.area.y + self.area.height / 2.0;
        let mark = Rect {
            x: self.area.x + theme.px(PADDING),
            y: (middle - side / 2.0).round(),
            width: side,
            height: side,
        };
        self.paint_mark(canvas, said, mark);
        if let Status::Linked { receipt, .. } = said {
            let Rect { x, width, .. } = self.link;
            theme.text(canvas, &self.shown, x, middle, theme.text);
            if self.over_link() {
                let y = (middle + theme.measure(canvas, &self.shown).height / 2.0).round();
                let line = Rect::new(x, y, width, theme.px(1.0));
                canvas.fill(&Path::rect(line), theme.text.with_alpha(150));
            }
            if receipt.is_some() {
                let x = self.link.right() + theme.px(2.0 * GAP);
                theme.text(canvas, COPIED, x, middle, theme.lit());
            }
        } else {
            let x = mark.right() + theme.px(GAP);
            theme.text(canvas, &said.text(), x, middle, theme.text);
        }
        if self.has_button() {
            self.button.paint(canvas, theme);
        }
        canvas.restore();
    }

    fn paint_mark(&self, canvas: &mut dyn Canvas, said: &Status, to: Rect) {
        let theme = &self.theme;
        let p =
            |x: f64, y: f64| Point::new(to.x + x * to.width / MARK, to.y + y * to.height / MARK);
        let line = |width| Stroke {
            width: theme.px(width),
            dash: None,
        };
        match said {
            Status::Linked {
                receipt: Some(_), ..
            } => {
                canvas.fill(&Path::ellipse(to), theme.accent);
                if self.ticked > 0.0 {
                    let tick = [p(4.6, 8.4), p(7.0, 10.8), p(11.4, 5.6)];
                    canvas.stroke(&drawn(tick, soft(self.ticked)), line(1.7), Color::WHITE);
                }
            }
            Status::Linked { .. } => {
                let ink = theme.secondary;
                canvas.stroke(&Path::ellipse(to.inset(theme.px(0.75))), line(1.5), ink);
                let arrow = Path(vec![
                    Segment::Move(p(5.6, 10.4)),
                    Segment::Line(p(10.4, 5.6)),
                    Segment::Move(p(6.8, 5.6)),
                    Segment::Line(p(10.4, 5.6)),
                    Segment::Line(p(10.4, 9.2)),
                ]);
                canvas.stroke(&arrow, line(1.5), ink);
            }
            Status::Connecting => {
                for x in [3.5, 8.0, 12.5] {
                    canvas.stroke(&Path::polyline(&[p(x, 8.0)]), line(2.5), theme.secondary);
                }
            }
            _ => {
                canvas.fill(&Path::ellipse(to), theme.failure());
                let mark = [p(8.0, 4.4), p(8.0, 8.6)];
                canvas.stroke(&Path::polyline(&mark), line(1.7), theme.panel);
                canvas.stroke(&Path::polyline(&[p(8.0, 11.5)]), line(1.9), theme.panel);
            }
        }
    }
}

const COPIED: &str = "Copied";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortened_link_keeps_both_ends_of_the_host_and_the_whole_path() {
        let short = |url, room| shortened(url, |link| link.chars().count() <= room);
        assert_eq!(
            short("https://a.example.com/m/aB3dE6gH", 40),
            "a.example.com/m/aB3dE6gH"
        );
        let long = "https://shots.design.example.com/m/aB3dE6gH";
        assert_eq!(short(long, 22), "shots…e.com/m/aB3dE6gH");
        assert_eq!(short(long, 3), "…/m/aB3dE6gH");
    }
}
