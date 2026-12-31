//! The text field of a surface: Linux has none without a toolkit.

use papershot_core::canvas::{Canvas, Color, Path, TextMeasure as _};
use papershot_core::document::contrast;
use papershot_core::event::{Key, Modifiers};
use papershot_core::geometry::{Point, Rect};
use papershot_core::surface::{TextField, caret_width};

use crate::canvas::Drawing;

const SELECTED: Color = Color::rgb(70, 130, 230).with_alpha(110);

pub struct Field {
    config: TextField,
    text: String,
    /// Bytes: the caret, and where the selection began.
    at: usize,
    anchor: usize,
    /// What has gone out on the left and at the top.
    scroll: Point,
    blink: Blink,
    pub pressed: bool,
}

#[derive(PartialEq)]
enum Blink {
    /// Moved just now: the next tick leaves it.
    Fresh,
    On,
    Off,
}

/// What becomes of a key.
#[derive(Debug, PartialEq)]
pub enum Answer {
    /// It is for the surface.
    Pass,
    Moved,
    Changed,
    Copy(String),
    Cut(String),
    Paste,
    /// Types something, if anything.
    Type,
}

impl Field {
    pub fn new(config: TextField) -> Self {
        let text = config.text.clone();
        let end = text.len();
        Self {
            at: end,
            anchor: if config.multiline { end } else { 0 },
            text,
            config,
            scroll: Point::default(),
            blink: Blink::Fresh,
            pressed: false,
        }
    }

    pub fn restyle(&mut self, config: TextField) {
        self.config = config;
    }

    pub fn tick(&mut self) {
        self.blink = match self.blink {
            Blink::On => Blink::Off,
            Blink::Fresh | Blink::Off => Blink::On,
        };
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn area(&self) -> Rect {
        // The caret and its edge reach over it.
        self.config.rect.inset(-4.0)
    }

    pub fn contains(&self, at: Point) -> bool {
        self.config.rect.contains(at)
    }

    fn selection(&self) -> (usize, usize) {
        (self.at.min(self.anchor), self.at.max(self.anchor))
    }

    fn selected(&self) -> Option<String> {
        let (start, end) = self.selection();
        (start != end).then(|| self.text[start..end].to_owned())
    }

    pub fn insert(&mut self, text: &str) {
        let mut text = text.replace("\r\n", "\n").replace('\r', "\n");
        if !self.config.multiline {
            text = text.replace('\n', " ");
        }
        text.retain(|char| char == '\n' || !char.is_control());
        let (start, end) = self.selection();
        self.text.replace_range(start..end, &text);
        self.go(start + text.len(), false);
    }

    fn go(&mut self, to: usize, selecting: bool) {
        self.at = to;
        if !selecting {
            self.anchor = to;
        }
        self.blink = Blink::Fresh;
    }

    /// The key itself; `Type` is followed by `insert`.
    pub fn key(&mut self, key: Key, held: Modifiers, drawing: &Drawing) -> Answer {
        use Key::*;
        let single = !self.config.multiline;
        if held.control && !held.alt && !held.meta {
            match key {
                KeyA if !held.shift => {
                    self.anchor = 0;
                    self.at = self.text.len();
                    return Answer::Moved;
                }
                KeyV => return Answer::Paste,
                KeyC | KeyX => {
                    let Some(text) = self.selected() else {
                        return Answer::Pass;
                    };
                    if key == KeyC {
                        return Answer::Copy(text);
                    }
                    self.insert("");
                    return Answer::Cut(text);
                }
                ArrowLeft => {
                    self.go(self.word_before(self.at), held.shift);
                    return Answer::Moved;
                }
                ArrowRight => {
                    self.go(self.word_after(self.at), held.shift);
                    return Answer::Moved;
                }
                Backspace => return self.erase(self.word_before(self.at)),
                _ => return Answer::Pass,
            }
        }
        if held.control || held.alt || held.meta {
            return Answer::Pass;
        }
        let (start, end) = self.selection();
        let collapses = start != end && !held.shift;
        match key {
            Escape => Answer::Pass,
            Enter | NumpadEnter if single || !held.shift => Answer::Pass,
            Enter | NumpadEnter => {
                self.insert("\n");
                Answer::Changed
            }
            Tab | ArrowUp | ArrowDown if single => Answer::Pass,
            Tab => Answer::Moved,
            ArrowUp | ArrowDown => {
                self.go(self.beside(key == ArrowDown, drawing), held.shift);
                Answer::Moved
            }
            ArrowLeft => {
                let to = if collapses {
                    start
                } else {
                    self.before(self.at)
                };
                self.go(to, held.shift);
                Answer::Moved
            }
            ArrowRight => {
                let to = if collapses { end } else { self.after(self.at) };
                self.go(to, held.shift);
                Answer::Moved
            }
            Home => {
                self.go(self.line_of(self.at).0, held.shift);
                Answer::Moved
            }
            End => {
                let (start, line) = self.line_of(self.at);
                self.go(start + line.len(), held.shift);
                Answer::Moved
            }
            Backspace => self.erase(self.before(self.at)),
            Delete => self.erase(self.after(self.at)),
            _ => Answer::Type,
        }
    }

    /// The selection, else what is up to `to`.
    fn erase(&mut self, to: usize) -> Answer {
        if self.at == self.anchor {
            self.anchor = to;
        }
        if self.at == self.anchor {
            return Answer::Moved;
        }
        self.insert("");
        Answer::Changed
    }

    fn before(&self, at: usize) -> usize {
        let last = self.text[..at].chars().next_back();
        at - last.map_or(0, char::len_utf8)
    }

    fn after(&self, at: usize) -> usize {
        at + self.text[at..].chars().next().map_or(0, char::len_utf8)
    }

    fn word_before(&self, at: usize) -> usize {
        let text = self.text[..at].trim_end();
        let Some(last) = text.chars().next_back() else {
            return 0;
        };
        let kind = is_word(last);
        text.trim_end_matches(|char: char| !char.is_whitespace() && is_word(char) == kind)
            .len()
    }

    fn word_after(&self, at: usize) -> usize {
        let text = &self.text[at..];
        let Some(first) = text.chars().next() else {
            return at;
        };
        let kind = is_word(first);
        let rest = text
            .trim_start_matches(|char: char| !char.is_whitespace() && is_word(char) == kind)
            .trim_start();
        self.text.len() - rest.len()
    }

    /// Where the line with this byte begins, and the line.
    fn line_of(&self, at: usize) -> (usize, &str) {
        let start = self.text[..at].rfind('\n').map_or(0, |end| end + 1);
        let end = self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |end| at + end);
        (start, &self.text[start..end])
    }

    fn beside(&self, down: bool, drawing: &Drawing) -> usize {
        let (start, line) = self.line_of(self.at);
        let next = if down {
            start + line.len() + 1
        } else {
            match start.checked_sub(1) {
                Some(end) => self.line_of(end).0,
                None => return 0,
            }
        };
        if next > self.text.len() {
            return self.text.len();
        }
        let x = drawing.x_of(line, self.config.font, self.at - start);
        let (start, line) = self.line_of(next);
        start + drawing.index_at(line, self.config.font, x)
    }

    fn height(&self, drawing: &Drawing) -> f64 {
        drawing.measure("", self.config.font).height
    }

    /// Of the first line.
    fn origin(&self, drawing: &Drawing) -> Point {
        let rect = self.config.rect;
        let top = if self.config.multiline {
            0.0
        } else {
            ((rect.height - self.height(drawing)) / 2.0).round()
        };
        Point::new(rect.x - self.scroll.x, rect.y + top - self.scroll.y)
    }

    fn index(&self, at: Point, drawing: &Drawing) -> usize {
        let origin = self.origin(drawing);
        let row = ((at.y - origin.y) / self.height(drawing)).floor().max(0.0) as usize;
        let mut start = 0;
        let mut lines = self.text.split('\n').peekable();
        for _ in 0..row {
            if let Some(line) = lines.next()
                && lines.peek().is_some()
            {
                start += line.len() + 1;
            } else {
                return self.text.len();
            }
        }
        let line = lines.next().unwrap_or_default();
        start + drawing.index_at(line, self.config.font, at.x - origin.x)
    }

    pub fn press(&mut self, at: Point, clicks: u32, selecting: bool, drawing: &Drawing) {
        self.pressed = true;
        let index = self.index(at, drawing);
        if clicks > 1 {
            let kind = |char: char| !char.is_whitespace() && is_word(char);
            self.anchor = self.text[..index].trim_end_matches(kind).len();
            self.at = self.text.len() - self.text[index..].trim_start_matches(kind).len();
            // Its movements would make it one character again.
            self.pressed = false;
        } else {
            self.go(index, selecting);
        }
    }

    pub fn follow(&mut self, at: Point, drawing: &Drawing) {
        self.go(self.index(at, drawing), true);
    }

    /// The box of the caret.
    fn caret(&self, scale: f64, drawing: &Drawing) -> Rect {
        let (start, line) = self.line_of(self.at);
        let row = self.text[..start].matches('\n').count() as f64;
        let height = self.height(drawing);
        let origin = self.origin(drawing);
        Rect::new(
            origin.x + drawing.x_of(line, self.config.font, self.at - start),
            origin.y + row * height,
            caret_width(height, scale).round(),
            height,
        )
    }

    pub fn paint(&mut self, canvas: &mut dyn Canvas, scale: f64, focus: bool, drawing: &Drawing) {
        let rect = self.config.rect;
        let caret = self.caret(scale, drawing);
        let keep = |start: f64, end: f64, first: f64, last: f64| {
            (end - last).max(0.0) - (first - start).max(0.0)
        };
        self.scroll.x += keep(caret.x, caret.right(), rect.x, rect.right());
        if self.config.multiline {
            self.scroll.y += keep(caret.y, caret.bottom(), rect.y, rect.bottom());
        }
        self.scroll = Point::new(self.scroll.x.max(0.0), self.scroll.y.max(0.0));
        let caret = self.caret(scale, drawing);
        let (font, color) = (self.config.font, self.config.color);
        let height = self.height(drawing);
        let mut at = self.origin(drawing);
        let (from, to) = self.selection();
        let mut start = 0;
        canvas.save();
        canvas.clip(&Path::rect(Rect {
            // Letters lean out of their box.
            x: rect.x - 1.0,
            width: rect.width + 2.0,
            ..self.area()
        }));
        for line in self.text.split('\n') {
            let end = start + line.len();
            if from < to && from <= end && to > start {
                let x = |index: usize| drawing.x_of(line, font, index.clamp(start, end) - start);
                // A selected end of a line is seen too.
                let tail = if to > end { font.size / 3.0 } else { 0.0 };
                let width = x(to) + tail - x(from);
                let mark = Rect::new(at.x + x(from), at.y, width, height);
                canvas.fill(&Path::rect(mark), SELECTED);
            }
            canvas.text(line, font, at, color, None);
            start = end + 1;
            at.y += height;
        }
        canvas.restore();
        if focus && self.blink != Blink::Off && from == to {
            let core = Rect {
                x: caret.x.round(),
                y: caret.y.round(),
                ..caret
            };
            let edge = scale.round().max(1.0);
            let color = color.with_alpha(255);
            canvas.fill(
                &Path::rect(core.inset(-edge)),
                contrast(color).with_alpha(200),
            );
            canvas.fill(&Path::rect(core), color);
        }
    }
}

fn is_word(char: char) -> bool {
    char.is_alphanumeric() || char == '_'
}
